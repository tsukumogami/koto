---
schema: plan/v2
status: Active
execution_mode: single-pr
split_mode_source: none
tracking_level: none
upstream: docs/designs/DESIGN-session-mode.md
milestone: "Session mode"
step_count: 5
---

# PLAN: session-mode

## Status

Active

## Scope Summary

koto gains a per-session mode record, presence leases, caller-reported
activity, and one read, `koto session mode get`, that answers whether a session
counts as interactive now and why. The read walks the session's anchor chain.
Writes that could extend presence are refused inside an agent session, so an
agent can't keep its own session interactive. The watcher's side and the
workspace adapter that consume the read live outside this repository.

## Decomposition Strategy

Walking skeleton. Step 1 lets a person at a shell set a session's mode and read
it back with its reason. That crosses the command line, the per-anchor mode
file, the backward chain walk and the answer object on a real anchor in a
scratch store, with the inside-session refusals in place from the start. Each
later step adds one behaviour the same read already reports: the launch lease
and its lapse, program leases and activity, a person's set from inside their
own session, and the neutrality and documentation work.

## Steps

### Step 1: a mode set from a shell reads back with its reason, along the chain

**Goal**: `koto session mode set` and `koto session mode get` cross the command line, the per-anchor `koto/anchor/mode` file and the backward chain walk on a real anchor in a scratch store. A person at a shell sets a session's mode, and a read under that runner id, or under a later id linked to it, answers interactive or not with its reason. The inside-session refusals are in place from this first step.

**Acceptance Criteria**:

- [ ] With no record on the chain, `get <id>` prints the answer object with `"interactive":true,"because":"no-record","record":null`, `v` 1, `anchored` true, `source` `koto`, empty `leases`, and null `ended`, `agent_switch` and `activity`, and exits 0.
- [ ] After `set <id> --mode auto --by person --label shell`, `get <id>` prints `"interactive":false,"because":"hand"` with the record's mode, origin `hand`, setter `person`, label and a millisecond UTC `set_at`.
- [ ] A `get` under a runner id whose anchor names the first anchor as its predecessor returns the same record, and a set under the new id replaces what that read shows.
- [ ] `set --by agent --mode auto` after a person's `hand` record leaves `because` `hand` and the person's mode, and prints `agent_switch` with its label and `set_at`; a later person set clears it.
- [ ] `set --by agent --mode interactive`, a malformed label, or a mode outside `auto`/`interactive` exits 2 with `{"error":{"code":"invalid_value",...}}`, and a later `get` shows nothing changed; a set on an unknown runner id exits 2 with `no_anchor`.
- [ ] With `CLAUDE_CODE_SESSION_ID` set to an id-shaped value, a set on a runner id outside that session's chain exits 2 with `other_session`, a set with `--by person` exits 2 with `person_turn_required`, and `--by agent --mode auto` on the session's own chain is accepted; with `CLAUDE_CODE_SESSION_ID` and `KOTO_ANCHOR` naming different ids, every set exits 2 with `other_session`.
- [ ] A mode file that doesn't parse, whose `v` isn't 1, or larger than 64 KiB makes `get` exit 3 with `store_unreadable`, and so does a chain longer than 256 anchors; a chain of exactly 256 reads.
- [ ] Two sets racing on one anchor leave one of the two records whole, never a mix.
- [ ] Importing a bucket does not bring in another host's `koto/anchor/mode`.
- [ ] The bench seeds 5,000 anchors and one `get` completes under 2 seconds opening only the chain's anchors.

**Check**: In a scratch `KOTO_HOME` with one anchor, run `koto session mode get <id>` and see `"because":"no-record"`; run `koto session mode set <id> --mode auto --by person --label shell`, then `get` again and see `"interactive":false,"because":"hand"`. Then `cargo test session_mode` passes.

**Dependencies**: None

**Files**: `src/session/mode.rs`, `src/session/anchor_chain.rs`, `src/session/anchor.rs`, `src/session/import_links.rs`, `src/host_env.rs`, `src/cli/session_mode.rs`, `benches/session_mode_read.rs`

### Step 2: a session launched interactive reads interactive at once and lapses to auto on time

**Goal**: A launcher records the mode a session was launched with through `koto session mode launch`, or as caller values on `get`. A launch `interactive` reads interactive straight away through a launch lease held for the person, and reads auto once the lease expires with nobody arriving. Each answer names which of those happened.

**Acceptance Criteria**:

- [ ] `launch <id> --mode interactive --by person --at <now> --label dispatch` then `get <id>` prints `"interactive":true,"because":"lease"` with one lease, holder `dispatch`, kind `launch`, `expires_at` 900 seconds after the launch time.
- [ ] `launch` with `--at` twenty minutes in the past records the lease as already ended: `get` prints `"interactive":false,"because":"record"`, `leases` empty, and `ended` with holder `dispatch`, kind `launch`, `how` `expired` and `ended_at` the launch time plus 900 seconds.
- [ ] With a lease live, the library read at a time past its expiry, given an injected clock, answers `because` `record` with `ended.how` `expired`, and the read writes nothing to the file.
- [ ] A second `launch` on a chain that already holds a record exits 0 and changes neither the record nor the leases.
- [ ] `set --by agent --mode auto` while the launch lease is live answers `"interactive":false,"because":"record"` with `ended.how` `agent_auto`, including when the lease sits on an older anchor of the chain. Ending a lease on an older anchor takes that anchor's own lock as well as the target's, so the locked write in `src/session/mode.rs` no longer locks the target anchor alone.
- [ ] A person's hand-set `interactive`, set right after the launch, still reads `because` `hand` after the lease would have lapsed, and the lease never overrides it.
- [ ] `get` with `--caller-mode interactive --caller-origin launch ...` on an anchor with no record answers as `launch` would. On a runner id with no anchor, it answers from the caller's values with `"anchored":false,"source":"caller"` and the implied launch lease, and writes nothing. A `get` with no caller values on a runner id with no anchor still exits 2 with `no_anchor`, as Step 1 left it.
- [ ] A caller's `hand` record replaces the chain's record only when strictly later and at most 60 seconds ahead of koto's clock.
- [ ] `launch`, or `get` with any `--caller-*` flag, run with `CLAUDE_CODE_SESSION_ID` set, exits 2 with `other_session`.

**Check**: In a scratch store, run `koto session mode launch <id> --mode interactive --by person --at <now> --label dispatch`, then `get <id>`, and see `"because":"lease"` with `expires_at` 15 minutes on. Repeat on a fresh anchor with `--at` twenty minutes ago, and see `"because":"record"` with `"how":"expired"`. Then `cargo test session_mode` passes.

**Dependencies**: Step 1

**Files**: `src/session/mode.rs`, `src/session/mode/tests.rs`, `src/session/anchor_chain.rs`, `src/cli/session_mode.rs`, `tests/session_mode_test.rs`

### Step 3: a program's lease and a reported activity keep a session interactive and lapse on time

**Goal**: A program outside any agent session holds a session interactive with `koto session mode lease`, renewing it on a timer and ending it with `--release`, and a caller reports that a person was active with `koto session mode activity` or as `--caller-active-at`/`--caller-active-label` on `get`. The read answers `because` `lease` or `activity` while either holds and falls back to the record once they lapse, with nothing running in between. None of these writes can be made from inside an agent session.

**Acceptance Criteria**:

- [ ] `lease <id> --holder window:main` then `get <id>` prints `"interactive":true,"because":"lease"` with one lease, holder `window:main`, kind `program`, `expires_at` 120 seconds after koto's clock; `--for 15` and `--for 900` are accepted, and `--for 14`, `--for 901` or a non-integer exit 2 with `invalid_value`.
- [ ] A second `lease` by the same holder replaces its expiry (whether or not the old one had expired) and still shows one lease; `--release` removes it at once and is not recorded in `ended`; releasing a holder with no live lease exits 0 and changes nothing.
- [ ] A program lease and the launch lease of the same name are separate: `lease --holder dispatch` and `lease --holder dispatch --release` act only on the program lease, and a live launch lease of holder `dispatch` is untouched.
- [ ] With a program lease live past its expiry, the library read on an injected clock answers `because` `record` (or `no-record`) with `ended` holder the program, kind `program`, `how` `expired`, and writes nothing.
- [ ] A seventeenth live holder on one anchor exits 2 with `invalid_value`; expired leases don't count toward the sixteen.
- [ ] An agent's `set --mode auto` leaves program leases live: the read answers `because` `lease`, not `record`. With no lease live, a person's activity reported within the window still answers `because` `activity` after an agent's `auto`.
- [ ] `activity <id> --at <t> --label <l>` keeps the latest report: an older one, or one more than 60 seconds ahead of koto's clock, is ignored and exits 0. `get` answers `because` `activity` within the window (900 seconds, or `--window`) and falls back once it passes; a person's `hand` record and a live lease still outrank it.
- [ ] `get` with `--caller-active-at` and `--caller-active-label` (the two together or not at all) applies activity as `activity` would, alone or beside the five `--caller-*` record flags; on a runner id with no anchor the caller-only answer carries it too.
- [ ] `lease`, `lease --release`, `activity`, and `get` with either `--caller-active-*` flag, run with `CLAUDE_CODE_SESSION_ID` set, exit 2 with `other_session` and change nothing.

**Check**: In a scratch store, run `koto session mode lease <id> --holder window:main --for 15`, then `get <id>`, and see `"because":"lease"`; wait 16 seconds and `get` again, and see `"ended":{"holder":"window:main","kind":"program","how":"expired",...}`. Then `koto session mode activity <id> --at <now> --label tty` and see `"because":"activity"`. Then `cargo test session_mode` passes.

**Dependencies**: Step 2

**Files**: `src/session/mode.rs`, `src/session/mode/tests.rs`, `src/cli/session_mode.rs`, `src/cli/store_guard.rs`, `tests/session_mode_test.rs`

Notes from step 2: `write_locked` takes a change returning `Reach` (end launch leases across the chain or not); `ModeFile::settle`, `take_launch_lease`, `refuse_inside`, `parse_time` and `CALLER_AHEAD_SECS` are there to reuse. Leases are already compared by (kind, holder) in `take_launch_lease`. Each new verb needs a classification in `src/cli/store_guard.rs` and an entry in its unguarded list, or `store_guard`'s test fails.

### Step 4: a person can set the mode from inside their own session

**Goal**: A person working in an agent session can set that session's mode as `person` with `koto session mode set --by person` from inside it, and koto accepts it only when the session's transcript shows the latest input was the person's own, fresh, typing. Everything else that steps 1 to 3 refuse inside a session stays refused, and an agent's `set --by agent --mode auto` on its own chain is still never refused.

**Acceptance Criteria**:

- [ ] Inside a session (`CLAUDE_CODE_SESSION_ID` id-shaped, or only `KOTO_ANCHOR` set), `set <own id> --mode interactive --by person --label <l>` exits 0 and `get` answers `"because":"hand"` when the transcript's last input is origin kind `human`, turn origin absent or `human`, prompt source absent or typed, queued or suggestion-accepted, outside a sidechain, not meta, not a compact replay, carrying the asked session id, and timed no more than 600 seconds before koto's clock.
- [ ] The same set exits 2 with `person_turn_required` and leaves the mode file byte-for-byte unchanged when the last input is a task notification, a message from another session (a queued-command attachment), a self-wake, carries any origin, turn-origin, prompt-source or wake-up label koto doesn't know, is older than 600 seconds, or names another session id; and when the transcript is missing, ambiguous, unreadable, 8,388,608 bytes plus one, has a complete line that isn't a JSON object with a string `type`, or isn't in the runner's format. A trailing unterminated fragment is ignored, not parsed.
- [ ] A transcript whose message text holds a sentinel string is read for the check, and the sentinel appears in no stdout, error object or file koto writes; a refusal message names the failed check, never transcript text.
- [ ] `set --by agent --mode auto` on the session's own chain still succeeds in every refusal case above; a person's set aimed off the session's own chain still exits 2 with `other_session`, and the scope check still runs before the transcript is opened.
- [ ] The transcript helpers `projects_root`, `find_record`, `open_plain` and the line-bounded reader live in one shared module that `src/decisions/prompt.rs` imports back, and the prompt check's existing tests pass unchanged.
- [ ] `lease`, `lease --release`, `activity`, `launch` and `get` with any `--caller-*` flag are still refused inside a session with `other_session`, whatever the transcript says.

**Check**: In a scratch HOME with an anchor for `<id>` and a fixture transcript whose last line is a fresh typed `human` input for `<id>`, run `CLAUDE_CODE_SESSION_ID=<id> koto session mode set <id> --mode interactive --by person --label tty` and see `"because":"hand"`; swap in a fixture whose last input is a task notification and see exit 2 with `person_turn_required`. Then `cargo test session_mode` and `cargo test person_turn` pass.

**Dependencies**: Step 3

**Files**: `src/transcript.rs` (new, moved from `src/decisions/prompt.rs`), `src/decisions/prompt.rs`, `src/session/person_turn.rs` (new), `src/session/person_turn/tests.rs` or fixtures under `tests/`, `src/session/mode.rs`, `src/cli/session_mode.rs`, `tests/session_mode_test.rs`

Notes from step 3: the person refusal to replace is the `if person` branch at the end of `check_scope` in `src/session/mode.rs`, which today returns `PersonTurnRequired` outright; it runs after the own-chain check, so the transcript check goes there and only for `Setter::Person`. `refuse_inside` is the separate gate for presence writes (`lease`, `release`, `report_activity`, `launch`, caller values on `get`) and must not consult the transcript. The CLI's `lease` and `activity` handlers call `refuse_inside` before parsing values, as `get` with caller values does. `write_locked` changes now return `Result<Reach, ModeError>`.

### Step 5: help names no watcher and the koto-user skill documents the mode

**Goal**: Nothing koto prints names a watcher tool, and an agent running koto-backed work learns from the koto-user skill what `koto session mode` does, how its answer is decided, and how a workspace connects a watcher to it without koto naming one.

**Acceptance Criteria**:

- [ ] The help for `koto session anchor correct` no longer names any other tool; it describes the caller generically, as a launcher that knows from its own launch record which session dispatched an agent session, and the command's behavior and output are unchanged.
- [ ] A test walks the whole clap tree and renders every command's long and short help, and fails when any of it contains `niwa` (case-insensitive). It fails today on the `anchor correct` help and passes after the cleanup.
- [ ] The same test, or a sibling, runs each `koto session mode` subcommand through its success answer and every error code it can exit with (`no_anchor`, `invalid_value`, `other_session`, `person_turn_required`, `store_unreadable`), and finds `niwa` in no stdout or stderr.
- [ ] The koto-user skill documents the five subcommands (`set`, `launch`, `lease` with `--release`, `activity`, `get` with `--window` and the `--caller-*` flags) with the answer object's fields, the read rule in its order (a person's hand-set mode, a live lease, recent activity, any other record, no record), the error codes with their exit codes, the in-session person set and its refusal check names quoted verbatim from `src/session/person_turn.rs`, and the adapter pattern in generic terms: a workspace-owned command that runs one `get` per question and maps `interactive` and `because` onto its watcher's contract. It names no watcher tool.
- [ ] koto-author and koto-adhoc are assessed for broken contracts and new surface; any change goes in this step, or the PR description records that neither needs one.
- [ ] koto-user's `evals.json` gains at least one eval on reading a session's mode (for example: an agent asked whether a session counts as interactive runs `koto session mode get` and reports `because`), and the skill evals run with results for the PR description.

**Check**: `koto session anchor correct --help` prints no `niwa`; the help-scan test passes, and fails when the old sentence is put back. `cargo test --test doc_names` passes over the new skill text. `scripts/run-evals.sh koto-user` grades every eval.

**Dependencies**: Step 4

**Files**: `src/cli/session_anchor.rs`, a help-scan test under `tests/`, `plugins/koto-skills/skills/koto-user/SKILL.md`, `plugins/koto-skills/skills/koto-user/references/command-reference.md`, `plugins/koto-skills/skills/koto-user/references/error-handling.md`, `plugins/koto-skills/skills/koto-user/evals/evals.json`

Notes from step 4: the check names are the `name()` values of `Refusal` in `src/session/person_turn.rs` (record, unreadable, size, format, no_input, sidechain, meta, compact, session, time, stale, not_person). The `Set` help in `src/cli/session_mode.rs` already describes the in-session person set; the skill can follow it and the help scan covers it. `lease`, `lease --release`, `activity`, `launch` and `get` with caller flags are refused inside a session with `other_session` and never read the transcript.

## Implementation Sequence

The steps run in order. Step 4 needs only step 1 and may run beside steps 2
and 3; step 5 comes last because it documents every command.
