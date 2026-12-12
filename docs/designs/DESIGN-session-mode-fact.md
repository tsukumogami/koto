---
schema: design/v1
status: Draft
problem: |
  koto has no per-session mode, and no cheap way to answer, for one agent
  session, which of its questions wait on a person, whether a given dialog asks
  one, and how they closed. Every question read today scans the whole store. A
  watcher that asks on every pass needs all of this by name, for one session,
  in under two seconds on a store of 5,000 sessions, through commands that
  never name the watcher.
upstream: docs/prds/PRD-session-mode-fact.md
---

# DESIGN: session-mode-fact

## Status

Draft

## Context and Problem Statement

koto keys each agent session by its runner's session id. The session's
anchor is a koto session named `anchor-<runner id>` whose header says it's an
anchor; it is never ticked. A resume or a `/clear` gives the session a new
runner id, and koto opens a new anchor for it with a dispatched-by link back
to the one before (`src/session/anchor.rs`). Nothing points forward, so a
reader that starts from the newest id can walk back, and one that starts from
an old id can't walk forward. The PRD requires exactly the backward walk: a
read under a new id with no record of its own returns the nearest earlier
record in the chain, and a set under an old id touches only that id.

There is no session mode in koto. The nearest thing is the per-decision run
mode (`attended`, `unattended`, `unknown`) a decision records from
`KOTO_RUN_MODE`, which describes one decision, not the session. The closest
precedent for a mutable per-session fact is `koto/anchor/authority`: a
koto-owned key on the anchor, rewritten in place on this host by a temporary
file and a rename, with no manifest entry, no event, and nothing sent to the
shared bucket.

Questions live in two places. The raiser's own session records each question
it raises and every withdrawal or moot entry for it. An answer is written into
the answering session, under `koto/aimed/<raiser session id>/<decision id>`,
and the answering process rings the raiser's wake file. When a person answers
through a prompt this host checked, koto first appends a line to
`koto-verified-here` in the answering session's directory, sealed with the
host's identity from `<koto root>/host-id`; a copy pulled from the bucket or
copied by hand has no such line and reads as remote. Each question carries a
tag, `#` and eleven hex digits of the SHA-256 of its identity, which koto
shows with the question when it's put to a person, and koto can already find
a call in the runner's transcript by call id (`find_record` and `read_call` in
`src/decisions/prompt.rs`).

What's missing is any read that starts from one session. `koto decisions open
--person` enumerates every local session. Finding the answer to one question
means finding which session holds `koto/aimed/<raiser>/`, and the only way
koto does that today, `local_aimed_holders`, also lists every session
directory. On a host holding 5,000 sessions that is the cost the PRD rules
out: each of the three reads must touch only the asked session's chain and
the questions it raised.

The PRD's requirements, restated here so this design stands on its own:

- **The mode record** (R1 to R5). A mode (`auto` or `interactive`), who set it
  (`person`, `agent`, or `starting-value`), a route label of 1 to 64
  characters from letters, digits, `.`, `_`, `:` and `-`, and a UTC time with
  millisecond precision, keyed by runner id. A set replaces the record whole,
  is refused with exit 2 (`no_anchor`, `invalid_value`) for a bad input, and
  two racing sets leave one of them whole. A read prints `v`, `runner_id`,
  `recorded`, `source` and, when there is one, `mode`, `set_by`, `label` and
  `set_at`. A read may carry a starting value: with an anchor and no record in
  the chain, koto records it once, as `starting-value` with label
  `starting-value:<setter>`; with no anchor, it answers the starting value
  unrecorded, `source` `caller`. Racing first reads record one value and both
  answer it.
- **Open questions** (R6). For one runner id and its earlier ids, the
  questions that wait on a person, each with its identity, and, given a call
  id, the identity of the question that call asks (`asked_by_dialog`), found
  by koto's tag in the call's input as the transcript records it.
- **How questions closed** (R7). For one runner id and its chain, from an
  optional time and for an optional identity: each closed question with
  `closed_at` and `how` (`answered-here`, `answered-elsewhere`, `closed`), and
  for a given identity a `question` of `closed`, `waiting` or `unknown`.
- **The watcher's three questions** (R8). `mode`, `leave-standing` and
  `reason-gone` can each be answered from one koto command's output by a
  configured command mapping it to the draft contract's words.
- **Final say** (R9, R10, R13). In a workspace that opts in, koto's mode
  answer replaces niwa's record in both directions; niwa's record supplies the
  starting value; a mode switched through niwa reaches koto first or is
  refused. The draft contract (tsukumogami/niwa#783) makes every answer
  additive, so it needs five changes, which go to niwa's contract owner.
- **The answered wake** (R11). Fixed text, written by niwa, holding three
  statements: a question the session was waiting on was answered; nothing was
  approved; read the answer where the question was raised and carry on.
- **Neutrality** (R12). Nothing koto prints names niwa; the help mention in
  `koto session anchor correct` goes.
- **Cost and safety** (R14 to R17). Under two seconds per read on 5,000
  sessions touching only the chain; no cache between invocations; a read that
  can't decide exits 3 with `store_unreadable` and prints no answer; an answer
  that came through the bucket or by hand never reads `answered-here`.

## Decision Drivers

- **Read by name, never by scan.** Each read's cost has to follow the asked
  session's chain and the questions it raised, not the store's size (R14). The
  existing scans stay as they are for the commands that use them.
- **One host's fact.** niwa and the sessions it watches run on one host, and
  the same-host rule (R17) already defines an answer by this host's identity.
  A mode that syncs through the bucket would let another host's stale write
  override a person's switch here.
- **Atomic, whole records.** Racing sets and racing first reads must leave one
  whole record (R2, R5), with no reader seeing half of one.
- **Neutral surface.** Command names, help, output and errors describe sessions
  and questions, never a watcher (R12). The contract's schema names
  (`niwa.session.question/v1`) can't appear in koto, so whatever speaks the
  contract lives outside koto.
- **Fail safe.** Any read that can't decide prints no answer object and exits 3
  (R16), so a mapping command reads it as a failure and the watcher leaves the
  session alone.
- **Reuse what koto already trusts.** Tag matching, transcript lookup, the
  verified-here note and the host identity exist and are tested; this design
  builds on them rather than adding parallel mechanisms.
- **Small surface for the plan.** The implementation should split into a few
  independently testable pieces: the record, the reads, the answer index and
  the neutrality cleanup.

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
