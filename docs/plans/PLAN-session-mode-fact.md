---
schema: plan/v2
status: Active
execution_mode: single-pr
split_mode_source: none
tracking_level: none
upstream: docs/designs/DESIGN-session-mode-fact.md
milestone: "session-mode-fact"
step_count: 10
---

# PLAN: session-mode-fact

## Status

Active

## Scope Summary

koto records each agent session's mode on its runner-id anchor, with who set it
and when, and answers for one session which of its questions wait on a person,
whether a dialog asks one, and how they closed. Four commands carry this
(`koto session mode set` and `get`, `koto decisions waiting` and `closed`), and a
workspace-owned adapter maps their output onto the watcher's contract. koto
refuses to record a person as the setter from inside an agent session unless the
current turn was typed by one.

## Decomposition Strategy

Walking skeleton. Step 1 records and reads back one session's mode and lists
its one open question to a person, through the real commands, the real
host-local record under the anchor lock, the anchor's holds pointers and the
bounded question index, on one anchored session. Step 2 closes the forged
person setter before anything relies on the record. Step 3 measures the
waiting read on a seeded 5,000-session store right away, since the cost bound
is the design's biggest risk and a miss would change the read path. The later
steps add the closed read, dialog matching, the chain across /clear and resume,
the fail-safe paths, the legacy scan, the bound for every read, and the
neutrality check with the koto-user skill.

## Steps

### Step 1: one session's mode and its open question, read by runner id

**Goal**: A caller records a session's mode and reads it back, and lists the session's open question to a person, all by runner id. The path crosses the command line, the host-local `koto/anchor/mode` record written under the anchor lock, the anchor's holds pointers and `Index::bounded`, on one anchor holding one session that raised one question aimed at a person.

**Acceptance Criteria**:
- [ ] `koto session mode set <id> --mode auto --by agent --label route:test` on an anchored id exits 0 and prints the record it wrote: `v`, `runner_id`, `recorded: true`, `source: koto`, `mode: auto`, `set_by: agent`, the label, and a UTC `set_at` with milliseconds.
- [ ] `koto session mode get <id>` run in a fresh process prints the same record.
- [ ] `koto session mode get` on an anchored id with no record prints `recorded: false` and exits 0.
- [ ] `koto session mode set` or `get` on an id with no anchor exits 2 with code `no_anchor`, and a bad mode or label exits 2 with `invalid_value`; neither writes anything.
- [ ] `koto decisions waiting <id>` prints `anchored: true` and the held session's open question in `questions[]` by its identity, and an answered or withdrawn question no longer appears.
- [ ] `koto decisions waiting` on an id with no anchor prints `anchored: false` with an empty list and exits 0.

**Check**: `cargo test --test integration_test session_mode_skeleton` opens an anchor, opens a held session that raises a question to a person, runs `set`, then `get` and `waiting` as separate processes, answers the question and runs `waiting` again; it passes with the objects above.

**Dependencies**: None

**Files**: `src/session/mode.rs`, `src/session/anchor_chain.rs`, `src/decisions/session_reads.rs`, `src/cli/session_mode.rs`, `src/cli/decisions.rs`

### Step 2: an agent can't record itself as a person

**Goal**: An agent can't use `koto session mode set --by person` to switch its own session and get around the rule that only a person's turn may change it. Inside a harness session, koto accepts `--by person` only when the session's transcript shows the current turn began with a prompt a person typed, under the same rule the watcher's own person-turn check applies; a starting value is recorded once and never as a person.

**Acceptance Criteria**:
- [ ] Inside a harness session whose transcript's current turn began with a person-typed prompt, `set --by person` exits 0 and `get` shows `set_by: person`.
- [ ] Inside a harness session whose current turn began with a tool result, a hook's injected text, or a resumed message, `set --by person` exits 2 with code `person_turn_required`, and `get` shows the record unchanged.
- [ ] A harness session whose transcript can't be found or read refuses `set --by person` with `person_turn_required`, never accepting it.
- [ ] Outside any harness session, `set --by person` exits 0 and records `set_by: person`.
- [ ] `set --by agent` exits 0 in every one of the cases above.
- [ ] `get --start-mode auto --start-by person --start-at <t>` on an unrecorded anchor records `set_by: starting-value` with label `starting-value:person` and `source: caller`, and a second `get` with a different starting value prints the first record unchanged.
- [ ] Before the person-turn rule is coded, the step records in its PR which watcher rule it matched and where that rule is defined.

**Check**: `cargo test session_mode_person_turn` runs the cases above against fixture transcripts (a person-typed turn, a tool-result turn, a hook-injected turn, a resumed turn, a missing transcript) and with no harness environment; every case passes with the exit code and `get` output listed.

**Dependencies**: Step 1

**Files**: `src/session/mode.rs`, `src/decisions/prompt.rs`, `src/cli/session_mode.rs`

### Step 3: the waiting read stays under two seconds on 5,000 sessions

On a seeded 5,000-session store, `koto decisions waiting` answers within two seconds through a batch holders lookup, with a directory and path counter as the primary check.

### Step 4: how a session's questions closed

`koto decisions closed` reports each closed question's identity, closed_at and how, with `--since` inclusive, `--question` closed|waiting|unknown, and answered-here only for an answer sealed on this host.

### Step 5: whether a dialog asks an open question

`koto decisions waiting --call` finds the call in the runner's transcript and reports `asked_by_dialog` from the question's tag.

### Step 6: the mode and questions follow the session across /clear and resume

Every read walks dispatched-by links back to the start, validating each name read from disk and stopping at 256 links.

### Step 7: reads fail safe under contention and damage

Concurrent sets resolve under the lock behind a barrier, a lock wait past five seconds and an unreadable store exit 3 `store_unreadable`, and the record is written through a hardened temporary file.

### Step 8: a chain with a legacy anchor still gets a correct answer

A chain whose anchor lacks `holds_recorded` takes the full scan with a five-second deadline ending in exit 3.

### Step 9: every read stays under two seconds on 5,000 sessions

The 5,000-session bench covers `get`, `closed` and `waiting --call` as well, each within the bound.

### Step 10: nothing koto prints names the watcher, and agents know the commands

The help mention is removed, a test walks every help text and output for the word, and the koto-user skill documents the four commands with adapter guidance and evals.

## Implementation Sequence

Step 1 comes first. Steps 2 through 6 each need only the skeleton and can run
side by side; step 3 should land before steps 4 and 5 grow the read path. Step
7 follows step 2, step 8 follows step 6, step 9 follows steps 4 and 5, and step
10 comes last. The niwa side (final say, starting value, the per-pass mode
question, the answered qualifier and the pre-record command) is niwa's work and
isn't a step here; its acceptance criteria wait on it.
