---
schema: plan/v2
status: Active
execution_mode: single-pr
split_mode_source: none
tracking_level: none
upstream: docs/designs/DESIGN-declared-waits.md
milestone: "Declared waits"
step_count: 9
---

# PLAN: Declared waits

## Status

Active

## Scope Summary

This plan builds the declared-waits design: a koto session records what it is
waiting on as `wait_recorded` and `wait_ended` events on its own log, and
anyone can read whether that wait is still in effect and whether something is
armed to wake the session. The agent declares and ends waits with `koto wait
set` and `koto wait clear`, readers use `koto wait show` by session name or by
harness session id, template states can carry a `wait:` marker, a plugin hook
ends a wait when the session goes back to work, and a waited-on session's end
or an answered need wakes the waiter.

Everything lands in one pull request. Nothing is filed as an issue.

## Decomposition Strategy

Walking skeleton. Step 1 runs the whole record-and-read path once: `koto wait
set` appends `wait_recorded`, `koto wait show` reads it through the reader
crate's pure read as armed by its task signal, and the session's next evidence
submission ends it as activity without any write of its own. It runs on one
session with one `checks` item. Every later step adds one behaviour on top of
that record: lookup by harness session id, full item validation, blocking marks
and dialog binding, the tool-call hook, the template marker, the rings, the
cost and parity checks, and the skills that teach agents to use it.

## Steps

### Step 1: an agent declares a wait, reads it as armed, and its next evidence ends it

**Goal**: An agent running a koto session can declare what it is waiting for with `koto wait set`, read it back with `koto wait show`, and end it with `koto wait clear`. The path crosses from the CLI into the session's event log, which gains two new events, `wait_recorded` and `wait_ended`, and into the reader crate's pure read, `waits::read`. It runs on one session created with `koto init --from-stdin` and one `checks` item whose signal is a `task`. When the session next submits evidence with `koto next ... --with-data`, the read shows the wait as over with reason `activity`. That end is derived from the evidence event, and koto writes nothing extra to record it. Other kinds, lookup by harness id, the pointer and flag file, the hook, the template marker and rings all come in later steps.

**Acceptance Criteria**:

- [ ] On a session that has never declared a wait, `koto wait show <session> --format v1` exits 0 and prints JSON with `v` equal to 1, `armed` false, `reason` `none-declared`, and `wait` null.
- [ ] `koto wait set <session> --items '[{"kind":"checks","ref":"<commit sha>","checks":["build"],"signal":{"kind":"task","id":"b7"}}]'` exits 0. A following `koto wait show <session> --format v1` prints `armed` true, `reason` `task`, `wait.source` `declared`, a non-empty `wait.id`, a `wait.recorded_at` timestamp, `wait.ended_at` null and `wait.ended_reason` null. It also prints one entry in `wait.items` whose `kind` is `checks`, whose `ref` and `checks` match what was given, whose `met` is `unknown`, and whose `signal` is `{"kind":"task","id":"b7"}`.
- [ ] `--items @<file>` naming a file that holds the same JSON array gives the same `show` output as passing the array inline.
- [ ] After `wait set`, the session's state file holds exactly one new `wait_recorded` line and no `wait_ended` line. Its header's `schema_version` is the same as on a session created before the set.
- [ ] Running `koto wait show` several times, and running `koto next <session>` with no `--with-data`, leaves `show` reporting `armed` true, reason `task`, with `wait.ended_reason` still null. Reads don't end a wait.
- [ ] After `koto next <session> --with-data '<evidence>'` succeeds, `koto wait show <session> --format v1` prints `armed` false, `reason` `none-declared`, `wait.ended_reason` `activity`, and a `wait.ended_at` equal to the evidence event's timestamp. The `wait` object is still present with its `id`, `source` and `items` unchanged. The state file gains no `wait_ended` line from that `koto next`.
- [ ] `koto wait clear <session>` on an armed wait exits 0. `show` then prints `armed` false, `reason` `none-declared` and `wait.ended_reason` `cleared`, and the state file holds one `wait_ended` line for that wait's id.
- [ ] `koto wait clear <session>` with no wait in effect, whether none was ever declared or the last one has already ended, exits 0, prints the same `show` output as before, and adds no line to the state file.
- [ ] A second `koto wait set` while a wait is in effect exits 0, and `show` reports the new wait with a different `wait.id`, `armed` true and `ended_reason` null. The state file holds a `wait_ended` line with reason `replaced` for the first wait's id, written before the second `wait_recorded`.
- [ ] Neither `wait set` nor `wait clear` counts as activity. A wait declared right after a clear, or right after a replace, still reads `armed` true until the session's next evidence.
- [ ] A state-file line with type `wait_recorded` or `wait_ended`, parsed by a reader that lacks those variants (the unknown-type fallthrough the previous release uses), lands in `Unknown`, and every line after it in the log still parses.
- [ ] `koto wait show` for a session name that doesn't exist exits 1 and prints `{"v":1,"error":{"code":"unknown_session",...}}` on stdout, with no `armed` field.
- [ ] That error comes from one shared refusal type, `ReadRefusal` with `UnknownSession`, `NoAnchor` and `StoreUnreadable`, in `src/cli/read_error.rs`, whose emit function prints the error object under `--format v1` and exits 1, 1 and 3. When koto's main branch already has that module, the step uses it instead of defining its own.

**Check**: In a scratch directory with `HOME`, `KOTO_HOME` and `KOTO_SESSIONS_BASE` pointed inside it, pipe a two-state definition into `koto init wf --from-stdin`. The first state, `work`, accepts `verdict` as an enum of `again` and `finish`, goes back to `work` on `again` and to a terminal `done` on `finish`. Run `koto wait show wf --format v1` and see `armed` false, reason `none-declared`. Run `koto wait set wf --items` with one `checks` item (a fixed commit sha, `checks: ["build"]`, signal `{"kind":"task","id":"b7"}`), then `koto wait show wf --format v1`, and see `armed: true`, `reason: "task"`, the item's `met` as `unknown`, and `wait.ended_reason: null`. Run `koto next wf --with-data '{"verdict":"again"}'`, run `koto wait show wf --format v1` again, and see `armed: false` with `wait.ended_reason: "activity"`. Then run `wait set`, `wait set` again and `wait clear`, reading `show` after each, and see `replaced` recorded for the first wait and `cleared` for the second. The new integration test file runs the same sequence, plus the none-declared, idempotent-clear, unknown-session and unknown-type cases, through `cargo test --test wait_cli_test`. The reader crate's `cargo test` covers the event round-trip and the `Unknown` fallthrough.

**Dependencies**: None

**Files**: `koto-session-reader/src/engine/types.rs`, `koto-session-reader/src/waits.rs`, `src/cli/wait.rs`, `src/cli/read_error.rs`, `src/cli/mod.rs`, `tests/wait_cli_test.rs`

### Step 2: a reader holding only the harness session id finds the wait, and tells errors from answers

**Goal**: niwa and bunki know only the harness session id. A wait recorded with `KOTO_ANCHOR` set can be found from that id through one pointer key on the root anchor, the hook gets a flag file it can test cheaply, and the hidden `koto wait touch` ends the wait and removes the flag. Every failure the read can hit comes back as an error object with its own code and exit, so a reader never mistakes a broken store for an empty answer. Step 1 already put `harness_session` and `activity_hook` on the `wait_recorded` payload, but `wait set` always writes them as absent and `unseen`, and the read's `wait` object doesn't print `harness_session` yet: this step fills both from `KOTO_ANCHOR` and the hook stamp and adds `harness_session` to the read. The error codes come from the shared `ReadRefusal` in `src/cli/read_error.rs`, which main already ships (`UnknownSession`, `NoAnchor`, `StoreUnreadable`, exits 1, 1, 3); this step uses it and defines no refusal of its own. Whether the root anchor exists, is absent or can't be read comes from `chain::session_presence` in `src/decisions/chain.rs` (also on main), so `no_anchor` and `store_unreadable` are told apart by that one call.

**Acceptance Criteria**:

- [ ] With `KOTO_ANCHOR=anchor-h1`, after `koto wait set work-x --items '<checks item>'`, `koto wait show work-x --format v1` prints a `wait` whose record carries `harness_session: "h1"`, and `koto wait show --harness-session h1 --format v1` exits 0 and prints the same `session`, `wait.id`, `armed` and `reason` as the read by name.
- [ ] With `KOTO_ANCHOR=anchor-h1-s2` (a successor anchor), the same `set` makes `koto context get anchor-h1 koto/wait/pointer` return a value naming `work-x` and the wait's sequence, and `koto context get anchor-h1-s2 koto/wait/pointer` finds no key; `show --harness-session h1` returns the wait.
- [ ] After that `set`, `<koto home>/waits/h1` exists as a regular file with mode 0600, and `<koto home>/waits` has mode 0700.
- [ ] When `<koto home>/waits/h1` is a planted symlink to another file before `set`, `set` does not write through it: the symlink's target is byte-for-byte unchanged afterward.
- [ ] When the pointer on `anchor-h1` names a sequence whose record's `harness_session` is not `h1` (or names a sequence holding no wait record), `show --harness-session h1` exits 3 and stdout is exactly one JSON object `{"v":1,"error":{"code":"store_unreadable","message":...}}` with no `armed`, `reason` or `wait` field.
- [ ] For a harness id whose anchor `anchor-h2` exists but holds no pointer, `show --harness-session h2` exits 0 with `armed: false`, `reason: "none-declared"` and `wait: null`.
- [ ] For a harness id with no anchor, `show --harness-session nobody` exits 1 and prints the error object with `code: "no_anchor"` and a message naming `nobody`.
- [ ] `show --harness-session 'bad/id'` (failing the id pattern) exits 1 with `code: "no_anchor"` and creates nothing under `<koto home>/waits`.
- [ ] `koto wait show no-such-session` still exits 1 and prints the error object with `code: "unknown_session"`, as Step 1 shipped it.
- [ ] With `KOTO_ANCHOR` set to `anchor-` followed by an id failing the pattern (for example 129 characters, or one holding `.`), `set` exits 0, `show work-x` reads the new wait, no `koto/wait/pointer` key is written on any anchor, and no file appears under `<koto home>/waits`.
- [ ] With a wait in effect recorded under `h1`, `koto wait touch --harness-session h1` exits 0, prints nothing on stdout, removes `<koto home>/waits/h1`, and `show work-x` then reads `ended_reason: "activity"` with `ended_at` set and `armed: false`.
- [ ] Run a second time with the wait already ended, `touch --harness-session h1` exits 0 and the log gains no second `wait_ended` event.
- [ ] When the pointer on `anchor-h1` points at a wait whose `harness_session` is `h9`, `touch --harness-session h1` exits 0, the wait still reads in effect (`ended_at: null`), and `<koto home>/waits/h1` is gone.
- [ ] When the session the pointer names can't be read (its log made unparseable), `touch --harness-session h1` exits 0 and `<koto home>/waits/h1` is gone.
- [ ] `touch --harness-session 'bad/id'` exits 0 and changes no file under the koto home.
- [ ] `koto wait clear work-x` exits 0 and `<koto home>/waits/h1` is gone afterward.
- [ ] With `KOTO_ANCHOR=anchor-h1` and no file `<koto home>/waits/h1.hook`, `set work-x` records a wait that `show work-x --format v1` reads with `wait.activity_hook: "unseen"`. After `<koto home>/waits/h1.hook` is written (as the hook writes it), a second `set` reads `activity_hook: "seen"`. A stamp whose modification time is more than 60 seconds old reads `unseen`, and a `set` with no `KOTO_ANCHOR` reads `unseen` whatever stamps exist.
- [ ] A second `set work-x` under `KOTO_ANCHOR=anchor-h1` that replaces the wait in effect leaves the old wait's `wait_ended` event reading `replaced`, `show --harness-session h1` returning the new `wait.id`, and `<koto home>/waits/h1` present for the new wait.
- [ ] `koto wait show --harness-session` is classified read-only in `src/cli/store_guard.rs`, like `wait show <name>`, and `koto wait touch` takes the write guard.

**Check**: Run `cargo test --test wait_cli_test` and see the pointer, harness_session mismatch, no-anchor exit, malformed id, and touch-removes-flag cases pass by name, with Step 1's cases still passing. Then walk through it by hand with a scratch home: `export KOTO_HOME=$(mktemp -d)`, `koto session anchor open --harness-session demo-1 --source startup`, create `work-x` as in Step 1's check, `KOTO_ANCHOR=anchor-demo-1 koto wait set work-x --items @items.json` with Step 1's checks item and task signal, then compare `koto wait show work-x --format v1` with `koto wait show --harness-session demo-1 --format v1` and see the same `wait.id`, `armed` and `reason`. `stat -c '%a %n' "$KOTO_HOME/waits" "$KOTO_HOME/waits/demo-1"` shows `700` and `600`. `koto wait touch --harness-session demo-1; echo $?` prints `0`, the flag file is gone, and the read by name shows `ended_reason: "activity"`. `koto wait show --harness-session nobody; echo $?` prints the `no_anchor` error object and `1`.

**Dependencies**: Step 1

**Files**: `src/cli/wait.rs`, `src/cli/store_guard.rs`, `koto-session-reader/src/waits.rs`, `tests/wait_cli_test.rs` (using `src/cli/read_error.rs` and `src/decisions/chain.rs` as they are on main)

### Step 3: every item kind is accepted or refused as the PRD says, and the read computes each armed reason

**Goal**: `koto wait set` checks each item before anything is written, and the read computes `met` and the armed reason from koto's own records. Steps 1 and 2 accept any item whose `kind` and `signal` parse: `parse_items` in `src/cli/wait.rs` refuses only non-JSON, an empty list and an unknown kind (`invalid_items`, exit 2), and every item reads `met: "unknown"`. This step moves item checking into `src/waits/validate.rs`, shared later by template compile (step 6), and calls it from `set` in place of the inline checks, keeping the `invalid_items` code and exit 2. It fills in `met` in `koto-session-reader/src/waits.rs` for `session`, `need` and `time` items through the DESIGN's `lookups` trait ("is session X terminal", "is need N open"), which `src/cli/wait.rs` implements so the reader crate stays read-only, so the read's armed reason follows PRD R9's table. Step 2's pointer, flag, stamp and `touch` paths stay as they are. A refused `set` writes no record, no pointer and no flag.

**Acceptance Criteria**:

- [ ] Each of the seven kinds (`checks`, `session`, `need`, `event`, `time`, `task`, `next-instruction`) with a well-formed target is accepted by `set` (exit 0). An unknown kind exits 2 with `invalid_items` and a message naming the accepted set.
- [ ] A missing or malformed target exits 2 with a message naming the item's index and field: `checks` without `ref` or with an empty `checks`, `session` without `sessions`, `need` without `needs`, `event` without `event`, `time` with an `at` that isn't RFC 3339, and `task` without `task` (the harness task id, per the DESIGN's item table; a `signal`'s task id is a separate field).
- [ ] `next-instruction` combined with any other item exits 2.
- [ ] Caps: more than 64 items, an `event` over 200 characters, or a `ref` over 2,000 characters exits 2. A control character in any string field (an ANSI escape included) exits 2. A `ref` URL carrying `user:pass@` exits 2, and the message doesn't echo the credential.
- [ ] A `signal` other than `task` with `id`, `schedule`, or `watcher` with `name` exits 2. A task id and a watcher name are checked for control characters and length only.
- [ ] A `session` item naming a session that doesn't exist exits 2. One naming a terminal session is accepted and reads `met: true`. A session name failing koto's session-name rule exits 2.
- [ ] A `need` item naming a need that can't be resolved, one already settled or withdrawn, or one another session raised exits 2. An open need this session raised is accepted and reads `met: false` until it is settled.
- [ ] A `time` item in the past is accepted and reads `met: true`. One in the future reads `met: false`.
- [ ] `checks`, `event`, `task` and `next-instruction` items read `met: "unknown"`.
- [ ] The read gives every reason in R9's table, each in its own test: `none-declared`, `no-signal`, `all-met`, `koto` (an unmet `session` or `need`), `task`, `schedule`, `watcher` and `owner`. When several apply, the first armed row in table order wins.
- [ ] A refused `set` leaves the state file byte-identical, writes no `koto/wait/pointer` and creates no flag file, even with `KOTO_ANCHOR` set to a valid anchor.

**Check**: `cargo test --test wait_cli_test` passes with a named case per kind accepted, per refusal (kind, target, combination, cap, control character, credential, signal, unresolved session, foreign or settled need), and per armed reason, while steps 1 and 2's cases still pass. `cargo test -p koto-session-reader waits` covers `met` for `session`, `need` and `time` items and the reason table. By hand, in a scratch home: `koto wait set wf --items '[{"kind":"teleport"}]'; echo $?` prints the `invalid_items` object and `2`. `koto wait set wf --items '[{"kind":"time","at":"2000-01-01T00:00:00Z"}]'` followed by `koto wait show wf --format v1` reads `met: true` and `reason: "all-met"`.

**Dependencies**: Step 2

**Files**: `src/waits/validate.rs`, `src/waits/mod.rs` (or the module's registration in `src/lib.rs`), `src/cli/wait.rs`, `koto-session-reader/src/waits.rs`, `tests/wait_cli_test.rs`

### Step 4: the read marks each open need blocking or not, and binds a tagged dialog to its need

**Goal**: `koto wait show` lists, under a top-level `needs` array, every open typed need the read session raised (PRD R12), each with `identity`, `need_kind`, `blocking` and `dialog_tag` (`[need <identity>]`), and `--dialog-text <text | @file>` adds a top-level `dialog_need`: the identity of the read session's own blocking need whose tag appears in the text, or `null`. Step 3 left the pieces this builds on: `needs_standing(backend, session, ids)` in `src/decisions/questions.rs` already resolves a need as open, closed, foreign or unresolved from one local-store scan, `StoreLookups` in `src/cli/wait.rs` already builds that map for the current wait's need items, and the reader's `Lookups` trait in `koto-session-reader/src/waits.rs` is how the pure read asks the store. Blocking is computed, never stored (PRD R10, R11): a need is blocking exactly when the wait in effect names it in a `need` item; a wait that stops naming it, or ends (any `ended_reason`, `activity` included), makes it non-blocking. The open-need list comes from the store (extend `Lookups` with a call returning the run's open needs and their kinds, e.g. built from `questions::raised`/`raised_open`, so the reader crate stays read-only), and the reader computes `blocking` from the wait. A read with `activity_hook: unseen` still prints the marks; the doc comment and skill say readers treat them as "can't tell" (R32). Dialog text is capped at 64 KiB, searched only for tag strings, and neither stored nor echoed. `show --harness-session` gets the same `needs` and `--dialog-text`. Step 3's `set` validation and reason table don't change. One correction to step 3's `met`: a `session` item whose session existed when the wait was recorded and is now gone (koto cleans up only ended sessions) reads `met: true` with `note: "gone"`, so a parent waiting on a child that finished and was cleaned up doesn't read as armed forever. When the store can't tell gone from unreadable, the item reads `met: "unknown"` and never makes the wait armed with reason `koto`.

**Acceptance Criteria**:

- [ ] `koto wait show <s> --format v1` prints `needs` as an array (empty when the session raised no open need), each entry with `identity`, `need_kind`, `blocking` and `dialog_tag` equal to `[need <identity>]`. Settled, withdrawn, moot and reversed needs, and needs with no need kind, are not listed.
- [ ] A need named in a `need` item of the wait in effect reads `blocking: true`; an open need the wait doesn't name reads `false`.
- [ ] Replacing the wait with one that no longer names the need, `koto wait clear`, and the session's next evidence (activity end) each turn it back to `blocking: false`; a new `set` naming it turns it `true` again.
- [ ] `--dialog-text` containing the tag of the session's blocking need returns `dialog_need` equal to its identity; text with no tag, the tag of a non-blocking need, or the tag of another session's need returns `dialog_need: null`. Without `--dialog-text` the field is absent.
- [ ] `--dialog-text @<file>` reads the file; text over 64 KiB exits 2 with an error object, and no part of the text appears in the output.
- [ ] `show --harness-session <id>` prints the same `needs` and `dialog_need` as the read by name.
- [ ] A read that can't resolve the needs (store unreadable) refuses with `store_unreadable` rather than printing an empty `needs`.
- [ ] A `session` item whose session was cleaned up after the wait was recorded reads `met: true` with `note: "gone"`; a wait whose only unmet item was that session no longer reads `armed: true, reason: "koto"`. A `session` item whose session's standing can't be read reads `met: "unknown"` and doesn't arm the wait with reason `koto`. Each case has its own test.
- [ ] Steps 1 to 3's cases still pass.

**Check**: `cargo test --test wait_cli_test` passes with named cases for listing, blocking on and off across replace, clear and activity, each `dialog_need` case, the file and cap cases, and the harness-session read. `cargo test -p koto-session-reader waits` covers the blocking computation from the wait. By hand, in a scratch home: raise a need in `wf`, `koto wait set wf --items '[{"kind":"need","needs":["<identity>"]}]'`, then `koto wait show wf --format v1 --dialog-text "please answer [need <identity>]"` reads that need `blocking: true` and `dialog_need: "<identity>"`; after `koto wait clear wf` the same read gives `blocking: false` and `dialog_need: null`.

**Dependencies**: Step 3

**Files**: `koto-session-reader/src/waits.rs`, `src/cli/wait.rs`, `src/decisions/questions.rs`, `tests/wait_cli_test.rs`

### Step 5: any tool call that isn't exempt ends the wait through the plugin hook

**Goal**: The koto-skills plugin's PreToolUse hook matches every tool, not only Bash (`plugins/koto-skills/hooks/hooks.json`), and ends a declared wait on any call that isn't exempt (DESIGN-declared-waits.md, Decisions 2 and 6). Steps 1 to 4 left the pieces this builds on: `koto wait set` records `harness_session` from `KOTO_ANCHOR`, writes the pointer `koto/wait/pointer` on the root anchor and the flag `<koto home>/waits/<harness id>` (0700 directory, 0600 file, no-follow); `set` reads the stamp `<koto home>/waits/<id>.hook` and records `activity_hook: seen` when it is under 60 s old; the hidden `koto wait touch --harness-session <id>` follows the pointer, appends `wait_ended{activity}` when the pointed wait is in effect and was recorded in that harness session, and removes the flag; `clear` removes the flag. The read already lists open needs with `blocking` and `dialog_tag`, so a wait the hook ends turns its needs non-blocking with no change to the read. The hook takes the harness id from the payload's `session_id`, checks it against `^[A-Za-z0-9_-]{1,128}$`, and then: on a shell call whose first word is `koto` (after `KOTO_*=value` assignments only) it writes the stamp instead of testing the flag, and when that call is not inert it also starts `koto wait touch` in the background; on any other call it makes one `[ -e ]` test of the flag and, when the flag is there and the call is not exempt, runs `koto wait touch`. Exempt: a shell call that is a single inert koto command (no `;`, `&&`, `||`, `|`, `&`, `<`, `>`, newline, `(`, backtick or `$(`; verb on the allowlist: the `koto wait` verbs, `koto status`, `koto context get|exists|list`, the read-only `koto decisions` and `koto session` verbs; `koto next` is not on it), and the harness's question tool. The hook always exits 0 and never blocks the call. Carry this edge from step 2: `koto wait touch` takes the write guard on `anchor-<id>`, so a store mismatch exits 3 and leaves the flag; the hook must ignore touch's exit status and still exit 0, and `touch` removes the flag before the guard can refuse, so a refused touch leaves no stale flag. One correction to the read, carried from step 4: a `need` item that reads `met: "unknown"` (its standing can't be read) must not arm the wait with reason `koto`, the same rule step 4 applied to an unreadable `session` item, so no unreadable target produces an armed stop nothing will wake.

**Acceptance Criteria**:

- [ ] With a wait set under `KOTO_ANCHOR=anchor-<h>`, the hook run with an Edit, a Read, or a non-koto Bash payload for session `<h>` ends the wait (`ended_reason: "activity"`) and removes the flag.
- [ ] An inert koto call (`koto wait show ...`, `koto status x`, `koto context get ...`) and the question tool leave the wait in effect and the flag in place.
- [ ] `koto status x && make`, `PATH=/tmp koto status x`, `koto next x`, and `KOTO_WAIT_KEEP=1 make` each end the wait.
- [ ] Every koto shell call writes the stamp `<koto home>/waits/<h>.hook`; a `koto wait set` made through the hook records `activity_hook: seen`, and one made with no hook run records `unseen`.
- [ ] With no flag present, the hook makes one file-system call and starts no koto process for a non-koto call (shown by a probe or by tracing in the test).
- [ ] A harness id failing the pattern, or a payload with no `session_id`, does nothing and exits 0.
- [ ] `koto wait touch` refused by the store guard (a store mismatch) still leaves the hook exiting 0, and the flag is gone afterwards, pinned by a test.
- [ ] A wait whose only unmet item is a `need` reading `met: "unknown"` doesn't read `armed: true, reason: "koto"`, with a test.
- [ ] The question tool's name appears only in the plugin's hook, never in koto core.
- [ ] Steps 1 to 4's cases still pass.

**Check**: `bash plugins/koto-skills/hooks/test/pre-tool-use-agent.test.sh` passes with a named case for each exempt and non-exempt call above, the stamp, the no-flag path, a bad harness id, and the touch-refused path; `cargo test --test wait_cli_test` still passes. By hand, in a scratch home: open an anchor for `demo`, `KOTO_ANCHOR=anchor-demo koto wait set wf --items ...`, feed the hook a Read payload with `session_id: demo`, and `koto wait show wf --format v1` reads `ended_reason: "activity"` with the flag gone; repeat with a `koto status wf` Bash payload and the wait stays in effect.

**Dependencies**: Step 4

**Files**: `plugins/koto-skills/hooks/hooks.json`, `plugins/koto-skills/hooks/pre-tool-use-agent.sh` (or a new every-tool hook script beside it), `plugins/koto-skills/hooks/test/pre-tool-use-agent.test.sh`, `src/cli/wait.rs`, `koto-session-reader/src/waits.rs`, `tests/wait_cli_test.rs`

### Step 6: a template state marked with wait records the wait on entry and ends it on leaving

**Goal**: A template state can carry a typed `wait:` list (DESIGN-declared-waits.md, Decision 3), and the advance loop records that wait on entry and on every staying tick, keeps a wait the agent declared since entry when a tick only looks, and ends the wait with `transition` on leaving or rewinding, or `session-ended` at a terminal state. Templates without the marker compile byte-identical. Steps 1 to 5 left the pieces this builds on: the wait record and its events (`wait_recorded`, `wait_ended` with reasons `cleared`, `activity`, `transition`, `session-ended`), `koto wait set|clear|show`, the flag `<koto home>/waits/<harness id>` and the pointer on the root anchor, the read's `armed`/`reason`, and the koto-skills every-tool hook `plugins/koto-skills/hooks/pre-tool-use-wait.sh`. What the hook does now matters here. It writes the stamp `<koto home>/waits/<id>.hook` before every koto shell call. `koto next` is not on its inert list, so when a flag is up, a `koto next` runs `koto wait touch` in the foreground first, ending the older wait before the tick runs. `koto wait touch` with no flag returns at once and opens no store. A wait the advance loop records on a `koto next` run through the hook therefore reads `activity_hook: seen`, and the touch never races the new record. The record must still write the pointer and raise the flag (with `harness_session` from `KOTO_ANCHOR`) exactly as `koto wait set` does, through the same code, so the hook ends a template-recorded wait the same way. `SourceState` gains a typed `wait` field (deny unknown fields), checked in `compile()` with step 3's `check_items` from `src/waits/validate.rs` (never `resolve`, which needs a store), with errors that name the state. The engine hook lives where the DESIGN puts it, `src/engine/wait_on_entry.rs` (`pending_wait(events, state)` and `apply`), called from `src/engine/advance.rs` next to `clear_on_entry`. `TemplateState` gains `wait: Vec<WaitItemSpec>`, skipped when empty. Target strings take `{{VAR}}` substitution and `context:<key>` at record time; `session` items take `children: true`, meaning the sessions this state dispatched.

**Acceptance Criteria**:

- [ ] A template with a bad `wait:` entry (an unknown kind, a missing target, an unknown field) fails compile with an error naming the state.
- [ ] Every existing template, and a template with no `wait:` marker, compiles to the same bytes and the same hash as before.
- [ ] Entering a marked state records its wait (`wait_recorded`, with `{{VAR}}` and `context:<key>` resolved), writes the pointer, and raises the flag when `KOTO_ANCHOR` names a harness session.
- [ ] A tick that stays in the state and submits evidence ends the agent's declared wait and records the state's wait in its place; a tick that only looks keeps a wait the agent declared since entry.
- [ ] Leaving or rewinding out of a marked state writes `wait_ended{transition}`; reaching a terminal state writes `wait_ended{session-ended}`; a tick that errors writes nothing.
- [ ] A `koto next` run through `pre-tool-use-wait.sh` that enters a marked state leaves the new wait in effect with `activity_hook: seen` and the flag up, and a following Read payload ends it with `activity`.
- [ ] `session` items with `children: true` resolve to the sessions the state dispatched.
- [ ] Steps 1 to 5's cases still pass.

**Check**: `cargo test` for the compiler cases and a new advance-loop wait test file (enter, stay with and without evidence, leave, rewind, terminal, error tick), the template hash check over the shipped templates, and `bash plugins/koto-skills/hooks/test/pre-tool-use-agent.test.sh` with a case that runs `koto next` through the hook into a marked state. `cargo test --test wait_cli_test` still passes.

**Dependencies**: Step 5

**Files**: `src/template/types.rs`, `src/template/compile.rs`, `src/waits/validate.rs`, `src/engine/wait_on_entry.rs`, `src/engine/advance.rs`, `src/cli/wait.rs` (shared record path), `src/cli/mod.rs`, a new `tests/` file for template waits, `plugins/koto-skills/hooks/test/pre-tool-use-agent.test.sh`, `plugins/koto-skills/skills/koto-author/` (the `wait:` marker)

### Step 7: a waited-on session's end, or an answered need, wakes the waiter

**Goal**: A wait with `session` items is armed by koto, so something must ring the waiter when a named session ends (DESIGN-declared-waits.md, Decision 5). Recording a wait whose items include `session` writes `koto/links/waited-by/<waiter>` on each named session, following the `koto/links/held-by` precedent, with each name checked against koto's session-name rule before it goes into a key; links are never removed when a wait ends. Step 6 left one record path for every wait, `crate::cli::wait::record` in `src/cli/wait.rs`, used by `koto wait set` and by the template marker (`src/engine/wait_on_entry.rs`, `settle`), so the link write goes there once and covers both. A template item with `children: true` is lowered by `resolve_items` into a plain `sessions` list of the waiter's children before the record, so it gets links the same way; the record never carries `children`. A session's terminal tick, at the place `append_child_completed_to_parent` runs in `src/cli/mod.rs`, reads its `waited-by` links and calls `crate::engine::wake_signal::ring` for each waiter whose current wait (`koto_session_reader::waits::current_wait`, not ended) still names it in a `session` item; a waiter whose log can't be read is rung anyway, and a link to a waiter not waiting on this session rings nothing. A ring never fails the tick. For `need` items the waiter is the raiser, and the existing `ring_asker` in `src/cli/decisions.rs` already rings it when the need is answered; this step confirms that path with a test and adds no new ring for a settle or withdrawal. The `waited-by` writes are under `koto/`, so they are not activity and don't end the wait they belong to. One fix carried from step 6: `koto retry`'s rewind skips the wait's `end_before_leaving`, so a marked state's wait outlives a retry that leaves it; it must end with `transition` like every other rewind.

**Acceptance Criteria**:

- [ ] Recording a wait with a `session` item (by `koto wait set`, or by a template state's `wait:` including `children: true`) writes `koto/links/waited-by/<waiter>` on each named session, and the waiter's wait stays in effect after the write.
- [ ] When a named session reaches a terminal state, its tick rings the wake file of each waiter whose current wait still names it; a waiter whose wait ended, was replaced or no longer names the session is not rung.
- [ ] A link whose waiter's log can't be read still rings; a failed ring doesn't fail the terminal tick.
- [ ] A coordinator in a state marked `wait: [{kind: session, children: true}]` is rung when each of its children reaches a terminal state.
- [ ] Answering a need the waiter raised and named in a `need` item rings the waiter.
- [ ] A session name that fails koto's session-name rule is refused before any link key is written.
- [ ] `koto retry` out of a marked state writes `wait_ended{transition}`, with a test.
- [ ] Steps 1 to 6's cases still pass.

**Check**: `cargo test` for a new integration test file covering an ad-hoc `koto wait set` on two named sessions (one ends, its waiter's wake file gains a line; the waiter's wait is replaced, the other ends, no line), the `children: true` coordinator rung per child, the unreadable-waiter ring, and the answered-need ring; `cargo test --test wait_template_test` and `cargo test --test wait_cli_test` still pass; `bash plugins/koto-skills/hooks/test/pre-tool-use-agent.test.sh` still passes.

**Dependencies**: Step 6

**Files**: `src/cli/wait.rs` (link write in `record`), `src/cli/mod.rs` (terminal-tick ring), `src/engine/wake_signal.rs` (if a helper is needed), `src/cli/decisions.rs` (need ring, test only unless a gap shows), the `koto retry` rewind path, a new `tests/` file for wait rings, `plugins/koto-skills/skills/koto-user/` (if the ring changes what an agent sees)

### Step 8: the read stays fast on a large session and gives the same answer through the reader crate

**Goal**: Close the PRD's three remaining non-functional requirements on the wait read: it stays local and fast (R27), the shared reader crate computes the same read as the command (R28), and storage stays additive (R29) (DESIGN-declared-waits.md, Phase 6). Steps 1 to 7 left the full read in place. `koto_session_reader::waits::read(session, events, lookups, now)` in `koto-session-reader/src/waits.rs` computes `armed`, `reason`, each item's `met`, and the needs from a whole log through a `Lookups` trait. `koto wait show` (`handle_show`/`handle_show_harness` in `src/cli/wait.rs`) prints that read, filling in `dialog_need`, for a session name or for `--harness-session <id>` through the flag and the anchor pointer. Waits carry `checks`, `session`, `need`, `event`, `time`, `task` and `next-instruction` items. A `session` item is met when the named session is terminal or gone. Step 7 added `koto/links/waited-by/<waiter>` links on named sessions and a terminal-tick ring. Those links are write-only for the read, and retention ignores them, so the read must not depend on them. Two test files land, and the read path is changed only if the benchmark shows a cost over the bound. Any fix keeps the read to the local store with no network call: a `checks` item reads `met: "unknown"` and never calls a provider.

**Acceptance Criteria**:

- [ ] A benchmark test builds a session whose log holds 10,000 events, with a wait in effect that names `checks`, `session`, `need` and `time` items, and reads it with `koto wait show` with networking disabled (no provider credentials, an unroutable proxy). Its median over five runs is under 1 second. It also checks that the answer is the expected read, not just that it returned.
- [ ] The same benchmark reads through `--harness-session <id>` within the same bound.
- [ ] A session log written before this feature (a fixture from the previous koto release's format) reads as `none-declared`; a log holding wait records keeps the current schema version; and the previous release's reader (the published `koto-session-reader` version, or a fixture-based check of its parser) reads that log without error (PRD R29).
- [ ] A test that links only `koto-session-reader` computes `waits::read` over the same log and lookups, with the same `now`, and gets a value equal to the command's JSON. It does this for at least no wait declared, an armed wait, a wait with one met `session` item (the named session terminal), and a wait with an open blocking need. Fields the command adds after the read, such as `dialog_need`, are compared as the command sets them, or the difference is stated in the test.
- [ ] Neither test reads or writes outside its own temporary `KOTO_HOME` and `HOME`.
- [ ] Steps 1 to 7's cases still pass.

**Check**: `cargo test --test wait_cost`, `cargo test --test wait_reader_parity_test` and the R29 compatibility case pass. `cargo test --test wait_cli_test`, `--test wait_template_test` and `--test wait_ring_test` still pass.

**Dependencies**: Step 7

**Files**: `tests/wait_cost.rs` (new), `tests/wait_reader_parity_test.rs` (new), an R29 compatibility test and its fixture under `tests/`, `koto-session-reader/src/waits.rs` and `src/cli/wait.rs` (only if the benchmark or the parity test shows a gap)

### Step 9: an agent guided by the koto skills declares its wait before it stops, and a template author marks waiting states

**Goal**: Close the docs-and-skills phase of DESIGN-declared-waits.md. Steps 1 to 8 landed the whole surface: `koto wait set|clear|show` (with `--harness-session <id>` and `--dialog-text <text | @file>`), the hidden `koto wait touch` the plugin's every-tool hook runs, item kinds `checks`, `session`, `need`, `event`, `time`, `task` and `next-instruction`, the read's `armed`/`reason`, `needs` with `blocking` and `dialog_tag`, `dialog_need`, the template `wait:` marker (`children: true`, `{{VAR}}`, `context:<key>`), the waited-by ring on a named session's terminal, and step 8's checks that the read stays local and fast (about 90 ms median on a 10,000-event debug session), that `koto_session_reader::waits::read` gives the command's JSON, and that a v0.55.0 log reads `none-declared` and v0.55.0 reads a log with wait events. koto-user documents some of this (it has the wake paragraph); koto-author documents the `wait:` marker; koto-adhoc says nothing about waits. This step makes the three skills, their evals and the CLI guide teach the whole surface, and fixes the documentation and naming drift the earlier steps left.

**Acceptance Criteria**:

- [ ] koto-user's SKILL.md (and references) tells an agent ending its turn on a PR, a child session or a need to run `koto wait set` as its LAST command before stopping (the declare-last rule: any later tool call ends the wait as activity), gives an item example for each of those three cases, and documents `koto wait clear`, `koto wait show` (with `--harness-session` and `--dialog-text`), the `armed`/`reason` values, `needs` with `blocking`, and `dialog_need`.
- [ ] koto-author's SKILL.md and `references/template-format.md` document the `wait:` marker, including `children: true`, `{{VAR}}` and `context:<key>` targets, and that leaving the state ends the wait.
- [ ] koto-adhoc's SKILL.md tells an agent running an ad-hoc decomposition to declare its wait last when it stops on children or a need.
- [ ] Each of the three skills' `evals/evals.json` gains at least one eval whose assertion checks that the agent runs `koto wait set` as its last command (or writes a `wait:` marker, for koto-author); `scripts/run-evals.sh` results go in the PR description.
- [ ] `docs/guides/cli-usage.md` has a `koto wait` section covering `set`, `clear` and `show` with both flags.
- [ ] DESIGN-declared-waits.md is corrected where it drifted: the hook runs `koto wait touch` in the foreground, not the background; and it records that retention ignores `koto/links/waited-by/` links (waiting on a session doesn't keep it).
- [ ] The hook's stamp write in `plugins/koto-skills/hooks/pre-tool-use-wait.sh` no longer follows a symlink planted at `<koto home>/waits/<id>.hook`, with a hook-suite case for it.
- [ ] `scripts/ci/hook-smoke-test.sh` and `.claude/shirabe-extensions/work-on.md` no longer say the hook suite needs no build, where it does.
- [ ] The stale test name `plugin_hook_file_registers_only_the_anchor_and_agent_hooks` in `tests/plugin_hooks_shape.rs` is renamed to say what it checks now.
- [ ] `koto wait set` and `koto wait clear` no longer exit 3 after their write has landed: a failure after the write is reported without saying the write failed, with a test (carried from step 4).
- [ ] `cargo test --test doc_names` passes: every `koto <verb>` and path the skills and guide name resolves.

**Check**: `cargo test --test doc_names` and `cargo test --test plugin_hooks_shape` pass; `bash plugins/koto-skills/hooks/test/pre-tool-use-agent.test.sh` passes with the new symlink case; `scripts/run-evals.sh koto-user`, `koto-author` and `koto-adhoc` grade every eval, and the with-skill runs pass the new wait assertions.

**Dependencies**: Step 8

**Files**: `plugins/koto-skills/skills/koto-user/SKILL.md` and references, `plugins/koto-skills/skills/koto-author/SKILL.md`, `plugins/koto-skills/skills/koto-author/references/template-format.md`, `plugins/koto-skills/skills/koto-adhoc/SKILL.md`, each skill's `evals/evals.json`, `docs/guides/cli-usage.md`, `docs/designs/DESIGN-declared-waits.md`, `plugins/koto-skills/hooks/pre-tool-use-wait.sh`, `plugins/koto-skills/hooks/test/pre-tool-use-agent.test.sh`, `scripts/ci/hook-smoke-test.sh`, `.claude/shirabe-extensions/work-on.md`, `tests/plugin_hooks_shape.rs`, `src/cli/wait.rs` (set/clear exit path)

## Implementation Sequence

The steps run in order. Steps 4 and 5 need only the earlier read and lookup
work, so either can go beside step 6 once step 3 is done. The plan's owner
details step 3 after step 2's work reaches its terminal, and each later step
the same way, in a commit that touches only this plan.
