---
schema: plan/v2
status: Active
execution_mode: single-pr
split_mode_source: none
tracking_level: none
upstream: docs/designs/DESIGN-koto-session-workflow-read.md
milestone: "Reading a harness session's workflow and position"
step_count: 6
---

# PLAN: Reading a harness session's workflow and position

## Status

Active

## Scope Summary

A harness session id leads to the workflows it ran. `koto session workflows
--harness-session <ID>` and the crate call `chain::session_workflows` return
each workflow's current state, its transitions with the times its log
recorded, and its position: n of m on a fixed path, and n with no total where
the template branches. The read finds a session's workflows through a small
holds pointer that `hold()` writes under each anchor that holds one, so its
cost follows the session's own data and not the store's size.

## Decomposition Strategy

**Walking skeleton.** Step 1 crosses the whole read on one input: the verb,
the crate walk, the local source's holds listing and the per-workflow
projection, run on a single workflow started under an anchor from a
fixed-path template and advanced twice. It answers the minimum read (current
state, transitions, position) and is read-only: the test plants the holds
pointer by hand, so nothing koto writes changes in that step.

Step 2 is the only step that changes what a koto command writes: `hold()`
records the pointer and new anchors carry a header mark. It stays apart from
the read-only steps so its behaviour change is reviewed on its own, and once
it lands step 1's read finds a ticked workflow unaided. Steps 3 to 6 thicken
the read without touching the writer: several workflows and the current pick,
damaged, removed and pre-release data, hostile input and limits, and the same
answer from the library call on a bucket store.

The work lands as one pull request. The repository declares no delivery
preference, everything is in one repository with no merge gate, and neither
the writer nor the read is useful alone, so nothing argues for a split.

## Steps

### Step 1: a harness session id reads back its workflow's state, transitions and position

**Goal**: `koto session workflows --harness-session <ID> --json` runs end to end on the local backend: the command line calls the crate walk `chain::session_workflows`, which reads the anchor family and each anchor's holds listing through `LocalDirSource` and builds every workflow's entry with the per-workflow projection (current state, transitions, position). It runs on one workflow started under an anchor from a fixed-path template and advanced twice, with the anchor's holds pointer planted by hand; the pointer writer is Step 2, so this step changes nothing koto writes.

**Acceptance Criteria**:

- [ ] With an anchor opened by `koto session anchor open --harness-session <ID>`, a workflow W started by `koto init` under `KOTO_ANCHOR=anchor-<ID>` and advanced two states by `koto next`, and a pointer written by hand at `<sessions>/anchor-<ID>/ctx/koto/holds/<W>`, `koto session workflows --harness-session <ID> --json` exits 0 and prints one JSON object with `"v": 1`, `"harness_session": "<ID>"`, `"store": "local"` and an `anchors` list naming `anchor-<ID>`. The top level carries exactly the keys `v`, `harness_session`, `store`, `complete`, `stop`, `refused`, `anchors`, `current` and `workflows`, and each workflow exactly `name`, `session_id`, `anchor`, `first_held_at`, `read`, `unreadable`, `current_state`, `terminal`, `finished_at`, `transitions` and `position`, with null where a value doesn't apply and no key left out. (AC1)
- [ ] `workflows` holds exactly one entry: `name` is W, `session_id` is W's session id, `anchor` is `anchor-<ID>`, `first_held_at` is the planted pointer's `at`, `read` is `"ok"` with `"unreadable": []`, `current_state` equals the `current_state` that `koto status W` reports, and `terminal` is false. The top-level `current` is W. After W is advanced to its success terminal with `koto next --no-cleanup`, so its state file stays and the removed-workflow read (Step 4) isn't involved, the same read shows `"terminal": true` and `"current": null`. (AC1)
- [ ] W's `transitions` has one entry per `transitioned`, `directed_transition` or `rewound` event in W's event log, in log order: three entries after `koto init` and two ticks, the first with `"from": null` and `to` the initial state, each with `"kind": "ordinary"`, and each `at` byte-equal to that event's `timestamp` string in the log. Events that don't change state (evidence, gates, context writes) don't appear. (AC2)
- [ ] A workflow that makes one ordinary transition, one directed jump and one rewind lists three entries after its initial one, with `kind` reading `ordinary`, `directed` and `rewind` in that order. (AC3)
- [ ] On a template whose five states form one chain to a single success terminal, W reads `"position": {"state": "with_total", "n": 3, "m": 5}` after two ticks. A workflow at the initial state reads n 1 of 5, one at the success terminal reads 5 of 5, and one rewound from the third state to the second reads 2 of 5. Adding self-loops, edges into terminals marked `failure`, or several conditional edges to the same next state leaves the read at `with_total` with the same m; a directed jump to a state off the chain reads `"m": null`. (AC4, AC5, AC7)
- [ ] A workflow held the same way but started from a template where one state has two distinct forward targets reads `"state": "without_total"` with `"m": null` at every state, and its `n` counts the states on its route (2 after one tick off the initial state). Each of the other template shapes AC6 names (a loop between two distinct states, two success terminals, no success terminal, a failure exit whose terminal isn't marked `failure`) also reads `"m": null` at every state. (AC6)
- [ ] For an id whose anchor is open and which has run no `koto init` or `koto next`, the read exits 0 and prints the `"v": 1` object with `"workflows": []` and `"current": null`. (AC17)
- [ ] For an id koto never opened an anchor for, the read exits 4, prints nothing on stdout, and writes `{"error":"unknown harness session","command":"session workflows","unknown":["<ID>"]}` to stderr. (AC18)
- [ ] An id that fails the anchor id grammar (`bad/id`, or one ending in `-s2` or `-closed`), a call with no `--harness-session`, and a call with an unknown flag each exit 2, print nothing on stdout, and write a JSON object with `error` and `command`, and no `unknown`, to stderr. (AC19, its exit 2 cases)
- [ ] At the end of this step, before any writer exists, `koto init` and both `koto next` calls leave nothing under `anchor-<ID>/ctx/koto/holds/` and no `holds_recorded` field in the anchor's header, so the read above found W only through the planted pointer. Step 2 replaces this with its writer criteria; no lasting test asserts the absence.
- [ ] Without `--json`, the read prints one tab-separated line for W: its name, its state, `3/5`, and `current`.
- [ ] The existing CLI snapshot and golden-output tests pass unchanged, and no existing command's exit codes change. (AC25)
- [ ] A reader looking up `koto session workflows` in the CLI usage guide finds its JSON output shown at `"v": 1` with every field, explains the three position states, gives the exit table (0, 2, 3, 4), says that adding a field leaves `v` at 1, and says this verb's refusals go to stderr while the older `koto session` reads print theirs on stdout. docs/STABILITY.md lists the output at `"v": 1` with its fields beside the read family's other outputs, and says adding a field leaves `v` unchanged. (AC26)
- [ ] docs/designs/DESIGN-koto-holder-and-reports-reads.md no longer reads as though `session origin` prints its refusal on stderr: its Key Interfaces text says the exit 4 refusal object has the shape `session origin` uses, that `session origin` prints its refusals on stdout, and that the read family's verbs print theirs on stderr, matching this design's Decision 4.

**Check**: In a scratch local store, run `koto session anchor open --harness-session demo-1`. With `KOTO_ANCHOR=anchor-demo-1` set, run `koto init` for a workflow `w1` from a template whose five states form one chain to a single success terminal, then advance it two states with `koto next`. Take `w1`'s session id from `koto status w1`, and write the file `<sessions>/anchor-demo-1/ctx/koto/holds/w1` by hand, mode 0600, with the body `{"v":1,"holder_session_id":"<w1's session_id>","at":"2026-12-01T10:21:10.540Z"}`. Run `koto session workflows --harness-session demo-1 --json` and note its exit code. Look for exit 0, `"v": 1`, one workflow `w1` whose `current_state` matches `koto status w1`, three transitions with the first `from` null and each `at` matching the `timestamp` of the same event in `w1`'s log byte for byte, `"position": {"state": "with_total", "n": 3, "m": 5}`, `first_held_at` equal to the planted `at`, and `"current": "w1"`. Then run the same command for `never-opened` (exit 4, empty stdout, the refusal object naming `never-opened` on stderr) and for `bad/id` (exit 2, the error object on stderr). The `anchors[].holds`, `complete` and `stop` values aren't checked here, since the anchor header mark that settles them is written in Step 2 and read in Step 4.

**Dependencies**: None

**Files**: `koto-session-reader/src/chain/`, `koto-session-reader/src/chain/workflow_view.rs`, `koto-session-reader/src/template/types.rs`, `src/cli/session_chain.rs`, `docs/guides/cli-usage.md`, `docs/STABILITY.md`, `docs/designs/DESIGN-koto-holder-and-reports-reads.md`

### Step 2: running koto under an anchor records the workflow so the read finds it unaided

**Goal**: A `koto init` or `koto next` run with `KOTO_ANCHOR` set now leaves a small holds pointer under each anchor it holds the workflow through, written only when it's missing, and anchors opened as new or as successors say in their header that they were created by a build that records holds. Step 1's read then lists a workflow that was simply ticked, with nothing planted, on the local and the cloud backend. This is the only step that changes what a koto command writes, and it touches nothing on the read side except one carried lint fix: Step 1 left `koto-session-reader/src/chain/workflow_view.rs` failing `cargo clippy --all-targets -- -D warnings` (`explicit_auto_deref` in the fixed-path filter, around line 144), and this step removes that needless deref with no change in behaviour.

**Acceptance Criteria**:

- [ ] `cargo clippy --all-targets -- -D warnings` and `cargo check --all-targets` pass on the step's head, Step 1's `explicit_auto_deref` in `workflow_view.rs` included, and the fix there changes no read output.
- [ ] `tests/session_workflows_test.rs` gains an end-to-end case in which a workflow ticked under `KOTO_ANCHOR` is listed by `koto session workflows` with no pointer planted by the test; Step 1's planted-pointer cases stay as they are.

- [ ] After `koto session anchor open --harness-session H` and a `koto init W` under `KOTO_ANCHOR=anchor-H`, the anchor's `ctx/koto/holds/W` exists with mode 0600 and a body of `v` 1, `holder_session_id` equal to W's session id and an RFC 3339 `at` with milliseconds, and `koto session workflows --harness-session H --json` lists W with no hand-planted file (AC22).
- [ ] A workflow whose held-by link to the anchor exists but whose pointer doesn't (deleted by hand, or ticked only by the previous release) has the pointer again after its next `koto next`, and the read lists it (AC22).
- [ ] Running the read, `koto session anchor open` (new, successor, reopened and continued opens) and the session-start hook leaves every anchor with no `ctx/koto/holds/` entry and no holds directory (AC22).
- [ ] Counted through the counting store, a `koto next` on a workflow whose pointer exists under its one holding anchor does the same number of writes as before this step and at most one more existence check; the `koto init` that first holds a workflow, and the first `koto next` on one that lacks the pointer, each do at most one more write per holding anchor (AC27).
- [ ] On the cloud backend, against the test bucket, the first hold makes one PUT to `<Ap>/<A>/ctx/koto/holds/<Wp>/<W>`, the host mirror then holds the same body at the matching path, and the next tick makes no bucket request and no write for the pointer (AC27).
- [ ] For a store with open and closed anchors and held workflows, the retention verdicts, what `koto session prune` removes, and the edges `koto session hierarchy` reports are the same before and after pointers are written, including for a closed anchor that gains a pointer from a tick after it closed (AC28).
- [ ] The pointer write appends nothing to the anchor's event log, and the first hold of a workflow under a freshly opened anchor still appends the anchor's `anchor_activity` event, as before this step (AC28).
- [ ] An anchor opened as new or as a successor carries `"holds_recorded": true` in its state-file header; a reopened anchor has no such field, a continued anchor's header is byte-for-byte what it was, and `koto status` and `koto session origin` print the same output for an anchor with the field as without it.
- [ ] With the anchor's `ctx/koto/holds` planted as a symlink to another directory, a tick exits 0 with the same stdout as without the symlink, nothing is written through the link, and the anchor stays without a pointer; with the anchor's directory removed, a tick doesn't recreate it.
- [ ] When two ticks race on a workflow's first pointer, exactly one pointer remains, its body is the one published first with that write's `at`, and no temporary file is left in the holds directory.

**Check**: With `KOTO_HOME` set to an empty scratch directory, run `koto session anchor open --harness-session demo`, then `ls "$KOTO_HOME/sessions/anchor-demo/ctx/koto"` and see no `holds` entry. Run `KOTO_ANCHOR=anchor-demo koto init wf-1 --template <any small template>` and see `ctx/koto/holds/wf-1` appear under the anchor with a JSON body naming wf-1's session id. Run `koto session workflows --harness-session demo --json` and see wf-1 listed. Note the pointer's body and modification time with `stat`, run `KOTO_ANCHOR=anchor-demo koto next wf-1`, and see the body and modification time unchanged: no second write.

**Dependencies**: Step 1

**Files**: `src/session/anchor.rs`, `src/session/links.rs`, `src/session/cloud.rs`, `koto-session-reader/src/engine/types.rs`, `tests/session_workflows_test.rs`, `koto-session-reader/src/chain/workflow_view.rs` (the lint fix only)

### Step 3: several workflows list in first-hold order with one named current

**Goal**: `koto session workflows --harness-session <ID>` reads a session that holds several workflows, across its anchor family, the way a person running them would expect: every workflow once, in the order the session first held it, with exactly one named current when any is live, and nothing from another session's family. Step 2 made `koto init` and `koto next` write the holds pointer under each anchor they hold through (under both a closed anchor and its family's current successor when the tick names the closed one), so this step's end-to-end cases plant no pointer except where a case is about a pointer with nothing behind it. The read side already dedups a workflow's pointers by family order, sorts by the clamped `first_held_at` with name order on ties, and picks current by the latest transition among live, readable, non-terminal entries (`koto-session-reader/src/chain/mod.rs`); this step proves that end to end, fixes whatever the cases show, and changes nothing koto writes.

**Acceptance Criteria**:

- [ ] Three workflows started in sequence under `KOTO_ANCHOR=anchor-<ID>`, named against their start order (for example `zeta`, `mid`, `alpha`), list in start order in `workflows`, each `first_held_at` equal to the `at` in its own pointer under `anchor-<ID>`, with no pointer planted by the test.
- [ ] `current` names the workflow with the newest transition among those that are not terminal: after ticking the first-started one last it is current; once it reaches its success terminal with `koto next --no-cleanup`, `current` moves to the live workflow with the next newest transition; with every workflow terminal, `current` is null.
- [ ] A session whose anchor has a successor `anchor-<ID>-s2` (opened as `koto session anchor open` opens a successor, with the first anchor closed by `koto session anchor close`) lists both anchors in `anchors`, in family order. A workflow started under the first anchor and ticked again after the close with `KOTO_ANCHOR=anchor-<ID>` (so it holds pointers under both) lists once, with `anchor` naming `anchor-<ID>` and `first_held_at` the pointer under that first anchor. A workflow started only under `anchor-<ID>-s2` lists with `anchor` naming `anchor-<ID>-s2`. Both sort together by first hold.
- [ ] Two harness sessions, each with its own anchor and workflows, read apart: neither read lists the other's workflows, and neither's `current` names the other's, including when the other's workflow moved most recently.
- [ ] A pointer planted under `anchor-<ID>` for a workflow that holds no held-by link to that anchor (it is held only by another session's anchor) lists nothing for `<ID>`, and the other session's read still lists the workflow under its own anchor.
- [ ] Where two workflows' `first_held_at` are equal to the millisecond, they keep name order, as a unit case in `koto-session-reader/src/chain/mod.rs` shows; no end-to-end case depends on two separate processes landing in different milliseconds without an ordering they control.
- [ ] `cargo check --all-targets` and `cargo clippy --all-targets -- -D warnings` pass on the step's head.

**Check**: In an empty scratch `KOTO_HOME`, open `anchor-demo`, then run `KOTO_ANCHOR=anchor-demo koto init zeta --template <small template>` and the same for `alpha`. `koto session workflows --harness-session demo --json` lists `zeta` then `alpha`. Run `KOTO_ANCHOR=anchor-demo koto next zeta --with-data <evidence>` and see `current` read `zeta`. Open a second harness session `other`, start a workflow under `anchor-other`, tick it, and see the `demo` read unchanged.

**Dependencies**: Step 2

**Files**: `tests/session_workflows_test.rs`, `koto-session-reader/src/chain/mod.rs` (unit cases, and a fix only if a case shows the read wrong)

### Step 4: damaged, removed and pre-release data read as partial, removed or flagged

**Goal**: `koto session workflows --harness-session <ID>` stays trustworthy when part of what it reads is damaged, gone, re-created or older than the holds record. Steps 1 to 3 left four gaps in `koto-session-reader/src/chain/mod.rs`: every anchor reads `holds: predates_record` (the anchor's header already carries `holds_recorded: true` when koto opened it as `new` or as a successor, written in `src/session/anchor.rs`, but the read never looks), so every answer carries `stop: "pointers_predate_record"`; a removed workflow is listed by its pointer alone with no state, because the read never consults the host's finished record (`src/session/finished.rs`, written by `write_finished_record` in `src/cli/mod.rs` when koto removes a session); a workflow removed and created again under the same name takes the old pointer's `at` as its first hold, though the design says it takes its own header `created_at` when the pointer's `holder_session_id` differs from its `session_id`; and the damage cases (template, log, link) are not yet proven end to end. This step closes those four and changes nothing koto writes, except where a case shows the writer wrong.

**Acceptance Criteria**:

- [ ] An anchor whose state-file header carries `holds_recorded: true` reads `"holds": "recorded"`; one without it reads `"holds": "predates_record"`. A family whose anchors were all opened by this release (as `new` or as a successor) has `stop` null and `complete` true; a family with one unmarked anchor (a header the test strips of the mark, standing in for a store the previous release wrote) has `complete: false` and `stop: "pointers_predate_record"`, unless a limit stopped the walk first. A `reopened` anchor reads `predates_record`.
- [ ] In a family holding workflows A and B, deleting A's compiled template, replacing it with invalid JSON, or growing it past 32 MiB lists A with `read: "partial"`, `unreadable` naming `template`, its current state and transitions still present, and an unknown position; B's entry is byte-equal to its entry before the damage; the read exits 0.
- [ ] In the same family, making A's event log invalid lists A with `unreadable` naming `log`, and making A's held-by link body invalid JSON lists A with `unreadable` naming `link`; B's entry is unchanged and the read exits 0. Neither damaged A is ever `current`.
- [ ] A workflow koto removed (for example with `koto session prune` in a scratch store, or the removal path that writes a finished record) lists with `read: "removed"`, never current; when the host's finished record for its name exists and its `session_id` equals the pointer's `holder_session_id`, the entry carries that record's state as `current_state`, `terminal: true` and its `finished_at`; when the record is missing or names another session id, those three are null.
- [ ] A workflow removed and then created again under the same name under the same anchor, so its pointer's `holder_session_id` differs from its new header `session_id`, lists once with `first_held_at` equal to its own header `created_at`, sorting after every workflow held before it, not at the old pointer's time.
- [ ] A store prepared as the previous release would leave it (an unmarked anchor holding a running workflow R and a finished workflow F, no pointers) reads with `complete: false` and `stop: "pointers_predate_record"`; after one `KOTO_ANCHOR=anchor-<ID> koto next R`, R is listed; F, never ticked again, is still covered by the stop. For an id whose anchor was opened under this release, the stop is absent.
- [ ] An anchor whose event log is invalid exits 3 with the verb's stderr error object, and a source that fails a read (a unit case over an in-memory `ChainSource` that injects the fault) returns the error the verb maps to exit 3.
- [ ] Assertions on an entry compare the fields the case is about, not the whole document, so Step 5's limits and Step 6's parity work don't need to rewrite them.
- [ ] `cargo check --all-targets` and `cargo clippy --all-targets -- -D warnings` pass on the step's head.

**Check**: In an empty scratch `KOTO_HOME`, open `anchor-demo`, start `a` and `b` under it, and read `demo`: both anchors' `holds` read `recorded` and `stop` is null. Delete `a`'s compiled template and read again: `a` is `partial` naming `template`, `b` unchanged, exit 0. Remove `b` through koto and read: `b` is `removed` with its finished state and `terminal: true`. Strip `holds_recorded` from `anchor-demo`'s header and read: `stop` is `pointers_predate_record`.

**Dependencies**: Step 3

**Files**: `koto-session-reader/src/chain/mod.rs` (reading the mark, the finished record and the re-created case, plus unit cases), `koto-session-reader/src/chain/local.rs` (a finished-record lookup on the `ChainSource` trait, if the trait needs one), `tests/session_workflows_test.rs`

### Step 5: hostile and oversized input stays bounded and reported

Refused names, confined template paths, clamped times and limit stops return a reported prefix of the unlimited answer at a cost that ignores unrelated sessions.

### Step 6: the library call matches the command on a local and a bucket store

chain::session_workflows on BucketChainSource returns what the command prints, for the same sessions on either backend.

## Implementation Sequence

The steps run in order, each on the one before. Step 6's bucket source could
start beside Step 3 once Step 1's walk exists, but it stays last so parity is
checked against the finished local read.
