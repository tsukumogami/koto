---
schema: design/v1
status: Draft
problem: |
  koto writes a person's answer only through `koto decisions answer`, which
  demands harness evidence (a question-tool prompt or a typed turn) and
  signs the answer with the machine key; every read that counts a person's
  answer checks that evidence. A program acting for the owner has none, so
  it can't close a need waiting on a person, and nothing in the record or
  the reads tells an owner's act through a program from an agent's.
upstream: docs/prds/PRD-wo5-owner-settles.md
---

# DESIGN: Owner settles a need through a program

## Status

Draft

## Context and Problem Statement

A need waiting on the owner is an escalation whose recipient is
`person:<handle>`. Typed needs (koto pull request 997, not yet merged) gives
it a kind (ask, action, check, review), a closed list of options, each with
a meaning (`confirmed`, `declined`, `overturned`, `done`), and the run read
`koto decisions raised <session>` that reports, need by need, the decider
and the reading of whoever settled it. That design defers two things to
this one: the route a program acting for the owner uses to settle, and the
record of who settled.

Today exactly one command records a person's answer: `koto decisions answer
<raiser> <id> --in <session> --by person:<handle>`, with either `--prompt`
(the harness call that put the question to the person) or `--typed` (the
person's own turn). koto checks the cited evidence against the harness
session's transcript on the machine, refuses an unattended `--typed`, signs
the answer with the machine's Ed25519 key under the
`koto-answer-attestation` domains, and writes it into the aimed area of the
`--in` session, which must exist and must not be the asker. The decider it
records is `Person{handle, surface: "terminal", link, entering}`, where
`entering` names the session, harness identifier and anchor koto observed.

Every read that decides whether a person's answer counts goes through one
predicate in the reader crate, `verified_person`, which requires an
`answered` answer with a prompt and a person handle, and then either a valid
attestation or this host's note that the evidence checked out. The closing
rule, `judge_closing`, uses it: a need waiting on a person closes only on a
verified person's answer, or on the raiser's own `settled` or `withdrawn`.
The raiser's settle is allowed only for a need whose `need` is `decision`,
with a basis citing a verified person's answer to another need with the
same label. Only an `answered` outcome rings the raiser's wake.

So the technical problem has four parts:

1. **A write path with no harness evidence.** A program, running with no
   agent session around it, must write an answer that closes a need waiting
   on a person (the PRD's R1 to R6). It has no prompt to cite, so it can't
   use the evidence check, and it may run on a machine where no key exists
   yet (R14: nothing to set up).
2. **Telling it apart from an agent's call.** The same command, called from
   an agent's shell, must be refused, using the signals koto already reads
   to place a decision in an agent session: a harness session identifier
   that passes the driver rule (1 to 128 characters from
   `A-Z a-z 0-9 . _ : -`) and a `KOTO_ANCHOR` naming an anchor the store
   holds (R8). Both are caller-controlled; the owner chose simplicity over
   strength, so the check need only stop an agent that doesn't hide them.
3. **Reads that count it without calling it evidence.** `verified_person`
   must admit the new answer for closing, owner gating, the limit of twenty
   and as a settle basis (R5), while every read reports it as
   `person-program` with reading `program`, never as `person` with reading
   `verified` (R7). An older koto must read it as not counting (R11).
4. **An agent's settle by option, at a bounded cost.** A raiser's own settle
   gains an option and its meaning, reads as the session's, and is one call
   with output at most 4 KiB, within 2 seconds on a 100-session store and 5
   seconds on the 1,000-session cost store (R9, R12).

The PRD leaves three questions to this design: the exact form of the rule
that tells a program's call from an agent's, the session the settlement is
recorded in, and whether a settlement on one machine reaches a raiser on
another. This design settles the first two and names the third.

The code affected sits in `src/cli/decisions.rs` (the answer handler and
its flags), `src/decisions/decider.rs` (observation and the decider
resolution), `src/decisions/attest.rs` (signing), the reader crate's
`decisions/decider.rs`, `decisions/questions.rs` and `decisions/body.rs`
(the decider shape, the counting predicate and the closing rule), and the
reads built on them.

## Decision Drivers

- **No knowledge of any caller (R10).** koto reads no file, variable or
  record of niwa, a desktop app or any other program. The route is one koto
  command; the program's name is opaque text it hands over.
- **Counts as the owner's answer, reads as a program's (R5, R7).** One
  predicate decides counting; a separate value decides what reads report.
  Changing what counts must not change what reads as verified.
- **Older koto degrades to "open" (R11).** No new decision kind or decider
  kind, which an older reader would mark unreadable. A new value inside an
  existing free-text field is safe.
- **One settlement per need (R6).** The existing write already serializes
  answers to one question; the design must not add a second write path
  that races it.
- **Nothing to set up (R14), either backend.** No new key, trust entry or
  configuration on one machine; the cloud backend stores the same entry.
- **Simplicity over strength.** The owner ruled that proof of who settled
  is simple: a caller without agent signals is trusted as the owner.
- **Bounded agent cost (R12, R13).** One invocation, small fixed output,
  no new scan beyond what the answer and settle commands already do.
- **Builds on typed needs as drafted.** Options, meanings, `need` values
  and the run read come from pull request 997's design; anything that
  changes there before it lands is re-checked here.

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
