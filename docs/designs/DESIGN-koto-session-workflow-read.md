---
schema: design/v1
status: Draft
problem: |
  koto records that an agent harness session ran a workflow only inside the
  workflow, as a held-by link to the session's anchor, so nothing under the
  anchor lists what it held. A read that starts from a harness session id
  has to scan every session in the store and then rebuild each workflow's
  current state, transitions and position from its log and template by hand,
  where the phase list koto already projects can't serve as a path length.
upstream: docs/prds/PRD-koto-session-workflow-read.md
---

# DESIGN: Reading a harness session's workflow and position

## Status

Draft

## Context and Problem Statement

A harness session reaches koto through its anchor. The session-start hook
runs `koto session anchor open --harness-session <ID>`, which creates the
anchor session `anchor-<ID>`, or a successor `anchor-<ID>-s2`, `-s3` when an
earlier one closed. Each `koto init` and `koto next` run with `KOTO_ANCHOR`
set calls `hold()` (`src/session/anchor.rs`), which writes
`koto/links/held-by/<anchor>` into the workflow session through the context
store and, at most once per tenth of the idle period, appends an
`anchor_activity` event to the anchor. The link lives on the workflow's side
only. The anchor's own directory holds nothing that names the workflows, and
the activity event is too sparse to stand in: the first hold after an open
usually falls inside the throttle window that `anchor_started` opened.

So the question "which workflows does harness session H run, and where is it
in each" has no starting point but the whole store. `koto session hierarchy`
answers its own question the same way, through `Graph::scan`, which reads
every session's header and `ctx/koto/` entries; it takes 2.9 s at 1,381
sessions and passes 10 s near ten thousand under load (koto#843), and the
forward-read design measured 3.1 to 6.0 s per call at 9,565 local sessions.
The PRD asks for a read whose cost follows the harness session (R19), so a
record has to exist on the anchor's side, written by the calls that already
write the held-by link (R16), at a cost a tick can carry (R22), and without
moving any retention verdict, hierarchy edge or activity event (R23).

Once a workflow is found, the answer has three parts koto doesn't compute
anywhere today:

- **Current state and transitions.** The state comes from three event types
  (`transitioned`, `directed_transition`, `rewound`), and the transitions list
  is those events in log order with their timestamps byte for byte, the first
  with a null source (R3, R4). Timestamps are milliseconds in new logs and
  whole seconds in old ones, so ordering by time means parsing, not comparing
  strings.
- **Position.** `ordered_phases` (`src/engine/project.rs`) lists every state,
  branch arms and failure exits included, so its length isn't a path length.
  The compiled template (`initial_state`, each state's `transitions[].target`,
  `terminal`, `failure`) holds what a path rule needs, but the crate's
  promised template surface today is `states.<name>.terminal` alone, and the
  load behind the phase list skips koto's hardened template read (koto#770).
  The PRD needs n of m on a fixed path (R5), a position with no total
  elsewhere (R6), and a field that tells the two from an unknown position
  (R7).
- **Damage, removal and order.** One bad template or log must stay with its
  workflow (R8). A lone workflow at its success terminal is removed by
  default, leaving only a host-local finished record under
  `<sessions>/.finished/<name>.json` (R9). Several workflows need one stored
  order and one current pick: the non-terminal readable workflow whose latest
  state change is newest (R10).

The read joins a family that is specified but not yet in the code:
`docs/designs/DESIGN-koto-holder-and-reports-reads.md` (Proposed) defines
`koto_session_reader::chain`, a read-only `ChainSource` with a local
implementation in the crate and a bucket one in koto, a shared `Limits`, the
stop values `hop_cap`, `request_budget`, `broken_hop` and
`pointers_predate_record`, an exit table (0 printed, 2 malformed or usage, 3
store unreadable, 4 unknown with `{"error","command","unknown":[...]}` on
stderr), and `"v": 1` outputs. None of `chain`, `ChainSource`, `StoreKind`
or `Limits` exists yet. That design also left four points open: `reports()`
takes no `Limits`; `request_budget` is missing from its exit table and its
reports output; several helper types are named but never sketched; and its
cost table prices reads at 4 KiB while `Limits.object_bytes` allows 64 KiB.
This design settles each the same way for its own read and says what the
family's other entry points take from it (R12 to R15, R18).

Two questions frame everything below, and the answers come first.

**Does a pointer under the anchor reopen the forward-read design's Decision
2?** No. That decision rejected keying a seat's *direct reports* by the
dispatcher's anchor, written at anchor open or in `hold()`, for five reasons.
Each one is about the reports read, and none carries over. Over-attribution
when one assistant session holds several workflow sessions is a defect when
the question is "which sessions did this seat dispatch"; here the set of
workflows the assistant session held is the answer. The added write in a hook
already over budget doesn't arise: this record is written in `hold()`, inside
`koto init` and `koto next`, and the hook and `koto session anchor open` write
nothing new. Picking up `-sN` successors is the scope R1 asks for, not a leak.
Verification costs one read, the workflow's own held-by link to that anchor,
and the read opens that workflow's state file anyway. The remaining reason,
that legs already give the main workers a workflow-level link, has no
counterpart, since nothing links a workflow to the harness session it ran
under except the held-by link itself. Decision 2 stands for the reports read
as written. This design adds a third pointer area beside its two and compares
it against a bounded scan in Decision 1 below.

**What does the read return for data written before any pointer existed?**
It flags it and doesn't scan. Every anchor created by a release that writes
the pointer carries a `holds_recorded` mark in the header that creation
already writes. An anchor without the mark (opened before the release, or
reopened under a name an older anchor used) reads `predates_record`, and the
whole answer then carries `complete: false` with
`stop: "pointers_predate_record"`: some workflows that anchor held may be
missing. Live workflows need no migration. `hold()` writes the pointer
whenever it finds it absent, not only when the held-by link is new, so a
pre-release workflow gains it on its next `koto init` or `koto next` and is
listed from then on; one never ticked again stays covered by the flag.
Decision 2 below weighs this against a fallback scan.

## Decision Drivers

- **D1. Cost follows the harness session (R19, R22).** The read opens objects
  belonging to the family's anchors and the workflows they held, never one
  per store session. A tick that finds the record present adds at most one
  existence check per holding anchor; one that finds it absent adds at most
  one write per anchor.
- **D2. Write only where koto already writes a workflow (R16, R23).** The
  record is written by `koto init` and `koto next`, never by the read, by
  `koto session anchor open` or by the session-start hook. It must sit
  outside `koto/links/` so retention and `hierarchy` never read it as an
  edge, and it must not land in the anchor's event log, where
  `record_activity`'s throttle reads the last event of any type and would
  start suppressing activity events.
- **D3. One family, one contract (R12 to R15, R18).** Exit codes, the error
  object, `Limits`, stop values, `"v": 1`, the crate home behind
  `ChainSource` and its bucket twin all come from the forward-read design.
  Where that design is still open, this one settles the point the same way
  for every entry point, so the family doesn't split.
- **D4. Nothing existing changes (R20).** No existing command's output or exit
  code moves. The new verb's stderr refusal can't change the stdout refusals
  `session origin`, `identity` and `hierarchy` print, and exit 4 must keep
  meaning only "unknown" for this verb, though `read_deadline` and
  `session prune` give 4 other meanings elsewhere.
- **D5. Never a wrong total or a silent omission (R5 to R7, R9, R17).** A
  position with a total is only ever the fixed path's length, a workflow
  that is gone is never current, and a list that may be short says so by a
  field rather than reading as complete.
- **D6. Damage stays local (R8, R21).** Every object comes through a
  size-capped hardened read, and a failure in one workflow's template, log
  or link marks that workflow, not the answer. Only the family's own anchors
  can fail the read (exit 3).
- **D7. Smallest useful read first.** The first consumer needs the workflow,
  its current state, its transitions with times and n of m. The pieces have
  to split so that read lands first, with the record that keeps it off the
  store scan, and with the behaviour-changing write in its own piece.
- **D8. The record must work on both backends.** Anchors live in the bucket
  under the cloud backend, so the record needs a bucket form a
  `BucketChainSource` can list, and the local one must follow the pointer
  rules the forward-read design already set (temp file and rename, no
  manifest entry, no event, `O_NOFOLLOW`, mode 0600).

## Considered Options

Not written yet: a later /design phase replaces this line.

## Decision Outcome

Not written yet: a later /design phase replaces this line.

## Solution Architecture

Not written yet: a later /design phase replaces this line.

## Implementation Approach

Not written yet: a later /design phase replaces this line.

## Security Considerations

Not written yet: a later /design phase replaces this line.

## Consequences

Not written yet: a later /design phase replaces this line.
