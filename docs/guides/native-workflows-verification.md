# Verifying native `/workflows` rendering

The initial render makes a koto session appear as a
native entry in Claude Code's `/workflows` screen; the phase-detail work enriches that entry
from a bare status into the session's real structure (ordered phases with the
active one marked, the active directive, per-phase evidence/gate outcomes, and a gate-blocked
session that reads as blocked). This guide covers the automated check, the
guard that checks a Claude Code release against the conventions koto relies
on, the rendered smoke check a maintainer runs against a real Claude Code, and
the manual live-TUI check.

The entry file is at contract version 6, or 7 when its template gives states
titles. Its top-level `status` uses only the
words Claude Code's screen knows (`running`, `completed`, `failed`, and
`killed` on an entry the retention sweep found stale; see "Stale entries"
below); it never reads `blocked`. koto's own classification (`running`, `blocked`, `completed`
or `failed`) is in `koto.status`. A gate-blocked session is written `running`,
with its active step as an `error` step carrying `blocked: true` and
`error: "gate <name>: FAIL"`, and a `summary` ending `· blocked on gate <name>`.
The manual steps below describe what Claude Code 2.1.314 draws for that file.

## Automated (CI / CLI)

`scripts/verify-native-workflows.sh` drives a real koto session with a real
template through the full publish → advance → render path and asserts both
features' "Verified when" criteria against the emitted `koto-<uuid>.json`:

```bash
cargo build
scripts/verify-native-workflows.sh
```

Expected output ends with
`ALL CHECKS PASSED: native /workflows rendering verified end-to-end.` The script
exercises everything koto owns:

- **The initial render** — single-session render with the current state, update on
  advance, done-on-completion, the no-write path when no target resolves (default
  path untouched), and the atomic `koto-<uuid>.json` filename.
- **The phase-detail enrichment** — the phases render in order with the active one marked, the
  active phase's directive is legible, a completed phase shows its gate outcome,
  and a session whose gate did not pass writes top-level `running`,
  `koto.status` `blocked`, a blocked `error` step reading
  `gate spirit_greeting: FAIL`, and a summary ending
  `· blocked on gate spirit_greeting`. A finished session writes every
  `workflow_agent` step `done`, with none left in `progress`.

The script pins koto's local session backend before its first koto call: it
exports `KOTO_SESSION_BACKEND=local` and unsets every cloud session setting,
for the main run and the no-publish run alike. Its sessions land only in its
own scratch directories, never in a shared store, so it can run twice in a row
on a host whose environment selects the cloud backend.

The `hello-koto` template's `awakening` state carries a command gate that fails
until a greeting file exists, so the first advance lands on a gate-blocked state
(the blocked case) and the second, after the greeting, completes —
exercising both statuses on one run.

The script does **not** confirm that Claude Code actually renders the file — CI
cannot drive the TUI — which is what the manual check below adds. The exact
enriched file shape is pinned by the golden fixture at
`tests/fixtures/native-workflows/enriched-shape.json` and koto's own shape test
(`tests/native_workflows_shape.rs`). Both sides of that comparison are koto's,
so a change on Claude Code's side is the convention guard's to catch.

## The Claude Code convention guard

`scripts/check-claude-code-conventions.sh` checks a Claude Code release for the
five conventions koto's entry depends on: the file shape, the status words koto
writes, the directory convention, the `CLAUDE_CODE_SESSION_ID` session variable
and the SessionStart hook input. It fetches two npm packages of the release,
never runs them, and searches their bytes for the probes in
`tests/fixtures/native-workflows/claude-code-conventions.json`:

| Convention | Where it looks |
|------------|----------------|
| File shape, status words, directory, session variable | the executable, in the Linux x64 package |
| SessionStart hook input | the types, `sdk.d.ts` in `@anthropic-ai/claude-agent-sdk` |

A probe is a stable literal (the anchor) and a name (the token) that has to
appear within a number of bytes on either side of it (the window), or inside the
block the anchor opens (the end). The session variable has no anchor: its name has
to stand somewhere in the executable by itself, not as part of a longer name such
as `CLAUDE_CODE_SESSION_IDENTITY_TOKEN`. The release checked by default is the one
recorded in `tests/fixtures/native-workflows/claude-code-release`.

### What a pass doesn't say

**The hook input is what Claude Code declares.** The types say which fields the
hook is sent; they aren't the program that sends them. A release whose program
and types disagree would pass. The guard takes the SDK version whose
`claudeCodeVersion` in the registry names the release, and fails with exit 2
when there is none or when the downloaded package names another release.

**Only the hook input can be looked at in newer releases.** Up to 2.1.337 the
executable holds JavaScript source text. From 2.1.339 on it's compiled ahead of
time and holds none: the names are still in it, but away from the code that uses
them, and one can be stored as part of a longer one, so finding a name proves
nothing. The guard counts `=>{`, which minified source is full of. It takes 1,000
or more as source text; 2.1.316 has 23,557 and 2.1.337 has 28,876, against 33 to
45 in the compiled releases measured. Without source text, the file shape, the
status words, the directory and the session variable are reported `not checked`,
never `ok`, and the run ends with a warning and exit 0. In CI the warning is an
annotation on the run's page.

On such a release this is what else covers them:

| Convention | What covers it |
|------------|----------------|
| Directory; file shape: `workflowName` | the rendered smoke check: it shows that one entry is found and drawn |
| Status words | the smoke check, for the one word its entry has; the others only as far as someone drives a session through them by hand |
| The other file-shape fields | the four names below, if one is gone; otherwise only a look at the screen by hand |
| Session variable | nothing automatic, and not the smoke check, which chooses the session's id itself and takes the directory from the hook; before each release someone looks inside a session whether it's set and shaped like a session id, and the release waits if not (`.claude/shirabe-extensions/release.md`), and step 1 of the manual check relies on it |

The smoke check is a maintainer's to run, and "Manual (live Claude Code TUI)"
below is done by hand, so apart from those four names nothing automatic covers
any of these. Claude Code drops an entry whose status word it doesn't know,
so a change to a word nobody tried would show only as missing entries.

Whether a release has source text is decided by that count alone, not by the
probes failing. A release that has it and lacks a name still fails.

A little of the file shape can still be seen without source text. Four names,
`workflowName`, `phaseIndex`, `promptPreview` and `resultPreview`, are rare enough
that one standing nowhere in the executable is gone, and that fails. Finding
them doesn't count as `ok`. The expectations file lists them under `gone`, with
why the other names, the status words and `workflows` aren't there. The guard
fails too if a later build merely stores names another way, so check a `gone`
failure with the smoke script before changing koto.

```bash
scripts/check-claude-code-conventions.sh                       # the recorded release
scripts/check-claude-code-conventions.sh --version 2.1.320     # a named release
scripts/check-claude-code-conventions.sh --version latest      # the newest release
scripts/check-claude-code-conventions.sh --cache-dir <dir>     # keep the tarballs in <dir> between runs
scripts/check-claude-code-conventions.sh --evidence <executable>  # a local executable, no download
scripts/check-claude-code-conventions.sh --evidence <executable> --types <sdk.d.ts>  # with the types
scripts/check-claude-code-conventions.sh --self-test           # the guard itself, no network
```

`--version latest` asks the registry for the newest release first, and the
run names the version it got, never the word `latest`. With the registry
unreachable it exits 2 like any release it can't fetch.

`--cache-dir <dir>` takes an existing directory outside the repository (one
inside it exits 64) and keeps the two packages' `.tgz` files there, nothing
else. A later run reuses a tarball only when its sha512 matches the
`dist.integrity` the registry reports for it; when it doesn't, the run says so,
naming the file, and fetches the package again. It combines with `--version`.

A run prints `checking Claude Code <version>`, a `FAIL` line for each probe
that failed, naming the convention and the item, and then one line per
convention reading `ok`, `FAIL` or `not checked`. Every convention is gone
through on every run, so one break never hides another. The exit status says
what happened: 0 nothing failed, 1 at least one convention failed, 2 the release
or its types could not be obtained (`could not obtain ...`, naming no
convention), 3 the recorded-release or expectations file is missing or
malformed, or the recorded release can't be checked in full (the message names
the file), 64 a usage error.

`--self-test` builds synthetic evidence from the expectations file alone,
checks every convention passes on it, then checks each convention's
demonstration mutation makes that convention fail. It also puts every token in
an unrelated place, and the session variable inside a longer name, where each
probe has to fail. Then it takes the source text away: the executable's
conventions have to read `not checked`, and a `gone` name or a loss in the types
still has to fail. It exits 1 when any of these stops holding.

`--evidence` takes a Claude Code executable you already have, for iterating on
probes offline, and `--types` an `sdk.d.ts` to go with it. Without `--types` the
hook input is `not checked`. To get an executable for a release, fetch the
package with install scripts off, outside the repository, and extract the one
file; don't run it:

```bash
cd "$(mktemp -d)"
npm pack --ignore-scripts @anthropic-ai/claude-code-linux-x64@2.1.337
tar -xzf anthropic-ai-claude-code-linux-x64-2.1.337.tgz package/claude
```

### In CI

The `claude-code-conventions` workflow runs `--self-test` first and then
checks one release, keeping the tarballs in a cache keyed by that release's
version. Which release depends on what started it:

| Trigger | Release checked |
|---------|-----------------|
| A pull request or push that touches the surface | the recorded release |
| The weekly schedule (Mondays 06:00 UTC) | the newest release; look for the `not checked` warning |
| A manual dispatch with `version` empty | the recorded release |
| A manual dispatch with `version` set | that release, or the newest for `latest` |

To check a named release without a commit:

```bash
gh workflow run claude-code-conventions.yml -f version=2.1.320
```

The job has a read-only token and no secret, so no trigger can change the
repository. GitHub disables a scheduled workflow after 60 days without
repository activity; if the weekly run stops appearing, re-enable it from the
Actions tab.

### Moving the recorded release

The recorded release is 2.1.337, the newest one seen with source text, so pull
requests check every convention. The guard refuses (exit 3) a recorded release
it can't check in full, so stay there until a newer one can be. Then:

1. Run `scripts/check-claude-code-conventions.sh --version <new>` and see that no
   convention reads `not checked`.
2. If a convention fails, update koto, or the probes when the convention still
   holds under a new spelling (see "When koto's file shape changes" below for
   finding a probe's anchor), until the run passes.
3. Write the new version into
   `tests/fixtures/native-workflows/claude-code-release`.
4. Open a pull request. The fixture change triggers the workflow, which checks
   the new recorded release.

### Showing it fail on each convention

`--alter <slug>` renames one item in an in-memory copy of the evidence before
the check (the file and the download are never changed), so you can see the
guard fail on that convention by name. Each command exits 1:

```bash
scripts/check-claude-code-conventions.sh --alter file-shape        # FAIL file shape: workflowName ...
scripts/check-claude-code-conventions.sh --alter status-words      # FAIL status words: killed ...
scripts/check-claude-code-conventions.sh --alter directory         # FAIL directory convention: "workflows" directory ...
scripts/check-claude-code-conventions.sh --alter session-variable  # FAIL session variable: CLAUDE_CODE_SESSION_ID not found
scripts/check-claude-code-conventions.sh --alter hook-input        # FAIL SessionStart hook input: transcript_path ...
```

`--alter` combines with `--version` and `--evidence`. On a release where that
convention is still `not checked` it exits 64, since it shows nothing there.
`--alter file-shape` fails there as well, because `workflowName` is then gone.

### When koto's file shape changes

`tests/native_workflows_conventions.rs` walks the shape fixture and fails naming
any field outside the `koto` block, or any node `type` value, that has no
file-shape probe. A field Claude Code doesn't read is listed under the
file-shape convention's `unread`, with the reason; `id`, `name` and a phase's
`detail` are there today. To add a field:

1. Add it to the contract in `src/workflows_surface/contract.rs`, regenerate
   the fixture with
   `cargo test --test native_workflows_shape -- --ignored --nocapture`, and
   commit the printed JSON.
2. Run `CARGO_BUILD_JOBS=2 cargo test --test native_workflows_conventions` and
   see it fail naming the new field.
3. Find where Claude Code's `/workflows` reader uses the field, in an executable
   extracted as above. The snapshot reader sits next to the literal
   `Failed to parse workflow snapshot`; the progress-node schema sits next to
   the `state` values `["start","progress","done","error"]`.
4. Add a probe to the file-shape convention: `item` is the field name, `anchor`
   a string literal or object key that stays put between releases (never a
   minified identifier, which changes every release), `token` the field as it
   appears there, and `window` the distance you measured plus some headroom. If
   Claude Code doesn't read the field, put it in the `koto` block or list it
   under `unread` with the reason instead.
5. Run the coverage test again, `scripts/check-claude-code-conventions.sh` and
   `--self-test`, and see each pass.
6. Finish with `scripts/check-claude-code-conventions.sh --alter file-shape` and
   see it still exit 1 naming `file shape`.

### When koto writes a new status word

Claude Code parses an entry's top-level `status` against its own list of
statuses and drops an entry whose word isn't on it, so every word koto writes
needs a probe in the status-words convention. Claude Code 2.1.337 lists them in
the workflow snapshot schema, `["pending","running","completed","failed","killed","paused"]`,
about 220 bytes before the progress-node state values
`["start","progress","done","error"]`, which is the anchor; each probe's token
is the quoted word, within 400 bytes. The window stops short of an unrelated
`status:"running"` about 750 bytes away, so a release that drops a word from
the list fails its probe.

`tests/native_workflows_conventions.rs` collects the top-level `status` of
every shape fixture (`enriched-shape.json`, and `reconciled-shape.json` for the
retention sweep's `killed`) and fails naming any word without a status-words
probe. Add the probe, then run the guard against the recorded release and with
`--alter status-words`, which renames `"killed"` and fails naming `killed`.

## The rendered smoke check

The guard shows that a release still has the names koto relies on; it can't
show that the screen draws the entry. `scripts/smoke-native-workflows-render.sh`
answers that in about a minute, on a maintainer's machine, against the Claude
Code installed there. Run it before a release (the release extension asks for
its outcome in the release notes).

```bash
cargo build
scripts/smoke-native-workflows-render.sh                    # write an entry and look for it
scripts/smoke-native-workflows-render.sh --no-entry         # open /workflows with no koto entry
scripts/smoke-native-workflows-render.sh --koto <path>      # a koto binary other than target/debug/koto
```

Without `--koto` it uses `target/debug/koto`, then `target/release/koto`, as
`scripts/verify-native-workflows.sh` does.

It needs an installed Claude Code that's logged in, `tmux` (3.0 or later),
`python3` and a built koto. It checks all four before it starts anything; the
only thing it runs first is `claude --version`, to name the release.

What it does:

1. Makes a scratch directory with `mktemp -d` (mode 700) and, inside it, an
   empty project directory, also from `mktemp -d`. Because the project
   directory is empty, trusting it loads no project settings.
2. Writes a settings file that registers
   `plugins/koto-skills/hooks/session-start-workflows.sh` as the SessionStart
   hook, through a wrapper that saves the hook's stdin and output in the
   scratch directory.
3. Starts `claude --session-id <uuid> --settings <file>` in a detached tmux
   session on a private tmux server (`tmux -L koto-smoke-<id> -f /dev/null`),
   so your own tmux server and configuration aren't touched.
4. Answers the folder-trust prompt only when the pane shows it, and nothing
   else. Claude Code lists "No, exit" first and has it selected. The harness
   sends `j`, which moves the selection in 2.1.316, and then the Down arrow if
   the pointer hasn't moved, which 2.1.358 needs. It presses Enter only once the
   pointer is on "Yes, I trust this folder". It waits up to 30 seconds for the
   hook's saved output.
5. Reads the session's workflows directory from the hook's output, and checks
   that it's `<project>/<uuid>/workflows` under
   `${CLAUDE_CONFIG_DIR:-$HOME/.claude}/projects/`.
6. Unless `--no-entry` is given, runs koto through
   `scripts/without-session-env.sh` with `KOTO_HOME` and `KOTO_SESSIONS_BASE`
   inside the scratch directory and the local session backend: `koto init` on
   the `hello-koto` test template, `koto workflows publish --dir <that
   directory>`, `koto next`. Your real koto sessions are never read or
   written. It reads the entry's `workflowName` back from the file koto wrote.
7. Waits up to 20 seconds for a screen with the line under the prompt box:
   `? for shortcuts`, or, with a permission mode on, the mode's name followed by
   `on (shift+tab to cycle)`.
8. Types `/workflows`, and presses Enter only when the autocomplete offers the
   command. An unknown command can be handed to the model, so it's never
   submitted, and the check sends no prompt to the model. It then reads the
   pane.

It prints one line, `<outcome>: Claude Code <version>`. On anything but
`rendered`, the reason and the captured pane follow it.

| Outcome | Exit status | When |
|---------|-------------|------|
| `rendered` | 0 | The pane shows the entry's `workflowName` |
| `not rendered` | 1 | The workflows screen (its list or its empty state) is shown without it; always the case with `--no-entry` |
| usage | 2 | An unknown option, or `--koto` with no value |
| `unavailable` | 3 | A prerequisite is missing or `--koto` isn't an executable file; a screen other than the folder-trust prompt came up (a login or onboarding screen, say), or the hook printed nothing within 30 seconds; or `/workflows` is unknown or disabled (`CLAUDE_CODE_DISABLE_WORKFLOWS=1`, a setting or an account policy) |

`unavailable` never reads as `not rendered`: it means the check couldn't tell.
The reason line says where it stopped. When a new Claude Code release words a
screen differently, that's the script's to follow, not a break in koto's entry.

`scripts/smoke-native-workflows-render_test.sh` tests how the script gets to
the screen, with stand-ins for `claude`, `tmux` and koto. It runs in CI and
says nothing about what a real Claude Code draws.

The captured pane and the saved hook payload can hold your email address,
organization and home path. They're kept only in the scratch directory, and
the pane is printed to your terminal and nowhere else. Redact a run before you
paste it anywhere public.

Cleanup runs after every outcome, and on Ctrl-C. It kills the private tmux
server, waits for Claude Code to exit, and removes the scratch directory.
Under `${CLAUDE_CONFIG_DIR:-$HOME/.claude}/projects/` it removes only the
`<uuid>.jsonl` file and `<uuid>/` directory for the run's own session UUID,
and that project's directory with `rmdir` when it's left empty. The UUID is
checked against a UUID pattern first, no removal uses a glob, and none follows
a symlink. Nothing else under that directory is touched.

### A recorded run

This is the full output of a real run, on the host this check was built on.
That host has Claude Code 2.1.316 but no `tmux`, so the run is `unavailable`
and names `tmux`, and it exited 3:

```text
$ scripts/smoke-native-workflows-render.sh
unavailable: Claude Code 2.1.316
missing prerequisite:
  tmux is not on the PATH
```

The `rendered`, `not rendered`, disabled and no-login runs need `tmux` and a
logged-in Claude Code, so they're a maintainer's to make on their own machine
(tsukumogami/koto#582).

## Manual (live Claude Code TUI)

This confirms the one thing the automated check cannot: that Claude Code renders
the emitted file. The rendered smoke check above automates its first three
steps: it hands koto the session's directory explicitly (step 1's
alternative), drives a koto session, and opens `/workflows`. The later steps,
which advance, block and complete the session, are still done by hand.

1. **Rendering is on by default.** A koto session driven inside a Claude Code
   session self-discovers that session's workflows directory from the
   `CLAUDE_CODE_SESSION_ID` environment variable Claude Code sets in every
   subprocess — no plugin, hook, or manual export required. A fully headless run
   (no Claude Code environment) still renders nothing.

   To opt out, set the flag to false:

   ```bash
   koto config set workflows.native false --user
   ```

   *Alternative (explicit handoff):* to point koto at a specific directory —
   useful for a non-standard layout — export it directly:

   ```bash
   export KOTO_WORKFLOWS_DIR="<projectDir>/<sessionId>/workflows"
   ```

2. **Drive a koto session.** In the same Claude Code session, run a workflow:

   ```bash
   koto init demo --template <template> --intent "demo"
   koto next demo
   ```

3. **Open `/workflows`.** The koto session appears as an entry named for the
   session, showing its phases in order with the active one marked, the active
   phase's directive, and — for a multi-phase workflow — each completed phase's
   evidence or gate outcome.

4. **Advance and reopen.** Run `koto next demo` again, then reopen
   `/workflows` — the active-phase marker moves to the new phase, the previously
   active phase shows its outcome, and the directive updates (refresh-on-open).

5. **Block on a gate and reopen.** Drive the session into a state whose gate
   does not pass, then reopen `/workflows`. On Claude Code 2.1.314 the entry is
   counted under "running" in the list's summary line, not under "completed".
   In its detail, the active step reads Blocked (a cross in the permission
   color) with `gate <name>: FAIL` as its Outcome, naming the gate that failed,
   and the line under the title ends `· blocked on gate <name>`. No step reads
   Stopped.

6. **Complete and reopen.** Drive the session to its terminal state, then reopen
   `/workflows`. On Claude Code 2.1.314 the header reads done, every phase
   reads done (the terminal phase `1/1`), and no step reads Stopped.

7. **Negative check.** With rendering opted out (`koto config set
   workflows.native false`) and no `KOTO_WORKFLOWS_DIR`, run a koto session and
   confirm `/workflows` is unaffected and no `koto-*.json` is written.

## Retention

A `/workflows` directory holds at most 10 koto entries. Every koto write into
the directory ends with a sweep of it: when more than 10 files there are koto's,
the sweep removes finished entries (any top-level `status` other than
`running`), the one with the oldest `startTime` first, until 10 are left. An
entry without a numeric `startTime` is ordered by its file's modification time,
and entries that tie are removed in ascending filename order. Each directory is
bounded on its own.

A live entry (`running`) is never removed to make room, and neither is the
entry the write just made, whatever its `startTime`. So while more than 10
sessions are live, the directory holds more than 10 koto entries; it comes back
to 10 as they finish and later writes sweep it.

The sweep only counts or touches a file it can prove koto wrote: a regular file
of at most 1 MiB named `koto-<session-id>.json` whose content carries koto's
marker (`id` equal to `koto-<session-id>`, `koto.sessionId` equal to
`<session-id>`, a numeric `koto.contractVersion` and a string `status`). Claude
Code's own `wf_*.json` files, and any other file, are left as they are and
don't count toward the 10: a `koto-*.json` that is a symlink, a directory, a
FIFO, unparseable, oversized or missing any part of the marker stays byte for
byte. The sweep opens a file without following a link and without blocking,
and checks the opened handle is a regular file before reading, so a name
swapped for a link or a FIFO after the listing is never followed and never
hangs the koto command. Right before it rewrites or removes an entry it checks
the file again, and leaves one that changed since it was read (its session
committed meanwhile).

A koto command killed between staging an entry and renaming it into place
leaves a `.koto-wf-*.tmp` file. The sweep removes those once they are more than
a minute old; a newer one may still be in flight, and a link or directory with
that name is left alone.

What a write costs: every sweep lists the directory once, with a stat (not
following links) of each `koto-*.json` and `.koto-wf-*.tmp` file. Within the
bound it reads only the entries last written more than 2 hours ago, the only
ones that can need a rewrite, so a directory of fresh entries costs the listing
and nothing more, and one old finished entry costs one read per write. Over the
bound it reads every `koto-*.json` file, up to 1 MiB each, to find the oldest
finished entries. A file that vanished, can't be removed or was removed by
another koto command's sweep at the same moment never fails the command, and
neither does a directory that can't be listed.

`tests/native_workflows_retention_test.rs` drives 30 sessions to completion
through the koto binary into one directory, checks that at most 10 entries are
there after each and that the 10 newest are left, and checks that a seeded
`wf_test.json` is untouched:

```bash
CARGO_BUILD_JOBS=2 cargo test --test native_workflows_retention_test
```

To see it by hand, build koto and run 30 one-step sessions into a scratch
directory with the same commands the test uses:

```bash
cargo build
scratch=$(mktemp -d)
export KOTO_HOME="$scratch/koto-home" KOTO_WORKFLOWS_DIR="$scratch/workflows"
cat > "$scratch/retention.md" <<'EOF'
---
name: retention-check
version: "1.0"
initial_state: start
states:
  start:
    transitions:
      - target: done
  done:
    terminal: true
---

## start

Begin.

## done

Finished.
EOF
for n in $(seq -w 1 30); do
  target/debug/koto init "r$n" --template "$scratch/retention.md" >/dev/null
  target/debug/koto next "r$n" >/dev/null
done
ls "$KOTO_WORKFLOWS_DIR"/koto-*.json | wc -l
```

The count printed is 10 or fewer.

### Stale entries

A session whose driver died (a crashed agent, a closed terminal) leaves its
entry `running`, and nothing else would ever change it. So the same sweep
reconciles stale entries: an owned entry still `running` whose file was last
written more than **2 hours** ago, the window after which `koto dashboard`
calls a session stalled, is rewritten as `killed`. Claude Code heads it
"stopped" and counts it out of the running total. Its summary gains
` · no activity since <YYYY-MM-DD HH:MM UTC>` and its `koto` block gains
`staleSince`; `docs/reference/session-feed.md` lists the exact fields. A
reconciled entry is finished, so the bound removes it in `startTime` order like
any other.

koto can't tell a dead driver from a session that is alive but quiet, such as
one waiting on a person's answer. Both read stopped once 2 hours pass, and the
session's next commit writes its entry as `running` again. A commit that lands
in the few system calls between the sweep's last check and its rewrite reads
`killed` until the commit after it.

Reconciliation needs a later koto write into the same directory, from any
session: nothing runs between writes, so a stale entry stays `running` until
then. `koto dashboard --once` is the live view; it classifies every session
from its log each time it runs.

The window, the race and a failed rewrite are covered by the retention
module's unit tests, which run on a fixed clock, and the restore on the next
commit by a materialize test that drives two sessions into one directory:

```bash
CARGO_BUILD_JOBS=2 cargo test --lib workflows_surface
```

## Notes

- koto writes `koto-<uuid>.json`, namespaced so it never collides with Claude
  Code's own `wf_*.json` files in the same directory.
- The write is atomic (temp-then-rename), so a `/workflows` reopen never sees a
  half-written file.
- The `/workflows` file format is an undocumented, version-coupled Claude Code
  surface. The phase-detail enrichment pins the enriched shape with a committed golden fixture
  (`tests/fixtures/native-workflows/enriched-shape.json`) and a shape test, so a
  koto-side change to the emitted shape fails loudly. A *Claude Code*-side
  change is what the convention guard above checks for, by reading the
  release. It checks that names are present, not what the screen does with
  them, so the rendered smoke check and the manual check are the ones that
  show the entry renders.
