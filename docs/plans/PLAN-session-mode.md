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

`lease`, `release` and `activity` with their periods, caps and future-time bound, all refused inside an agent session.

### Step 4: a person can set the mode from inside their own session

The person-turn check admits a set only after a fresh, person-labelled latest input in the transcript and refuses everything else.

### Step 5: help names no watcher and the koto-user skill documents the mode

The `koto session anchor correct` help cleanup, a test that scans every help text and output for a watcher name, and the koto-user skill section.

## Implementation Sequence

The steps run in order. Step 4 needs only step 1 and may run beside steps 2
and 3; step 5 comes last because it documents every command.
