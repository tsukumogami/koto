---
schema: design/v1
status: Draft
problem: |
  koto's only record of what a session wants from a person is an `escalate`
  question whose options are packet labels with no meaning, and every open
  question counts toward the terminal tick's `open_question` hold, the owner
  gate and the per-run limit of twenty. The tree-scoped read (`decisions open
  --person --at`) returns items without a kind or options, and a session with
  no workflow has no read of what became of the questions it raised.
upstream: docs/prds/PRD-typed-needs.md
---

# DESIGN: Typed needs

## Status

Draft

## Context and Problem Statement

A question in koto is an `escalate` decision whose subject carries a typed
recipient (`session:`, `anchor:` or `person:`). The subject shape is fixed in
`src/decisions/body.rs` (`ESCALATE`: required `question`, `text`, `recipient`;
optional `packet`, `label`, `need`, `state`, `key`, `links_to`), and the shared
reader crate (`koto-session-reader/src/decisions/body.rs`) parses the same
shape for other tools. Nothing records a question as closed: `resolve()` in
`src/decisions/questions.rs` derives open, answered, settled or withdrawn on
every read from the addressee history and the closing entries.

The feature asks for four kinds of need a session can raise to a person: an
`ask` (an answer owed), an `action` (a step only the person can take), a
`check` (an assumption to confirm or correct) and a `review` (a result to look
at). Each need offers one to 64 options, and each option carries a meaning
from a closed set, `confirmed`, `declined`, `overturned` or `done`, limited
per kind: an ask admits confirmed, declined and overturned; an action admits
done and declined; a check admits confirmed and overturned; a review admits
confirmed, declined and overturned. The meaning is fixed when the need is
raised. A question raised as today, with no kind, reads as an `ask`, and a kind
is accepted only on a need addressed to a person.

Five parts of the existing code are in the way.

**Options have no meaning.** Options live today in packet content stored by
`decisions content` and referenced by the subject's `packet` hash; the parser
in `src/decisions/prompt.rs` reads each option's `label` and ignores the rest.
A person's answer through `--typed ... --option` or `--prompt` records the
picked label as the answer's `text` (`src/cli/decisions.rs`, around line
1905), and the signed attestation (`koto-answer-attestation-v2`) signs that
label and the packet's digest. A raiser learns the outcome only by comparing
that text to the labels it wrote.

**Every open question counts as one.** Three counts share the `is_open` test.
`raised_open` drives `tick_hold`, which keeps the raiser at its terminal tick
with retention reason `open_question`. `Combined::gate_json` in
`src/decisions/fleet.rs` fails the owner gate (`decisions open --person --at
--gate`) on any open item. `open_to_person`, called by `check_person_limit`,
refuses a raise or a pass-up to a person that would make the run's
twenty-first open item waiting on a person (`PERSON_LIMIT = 20`). The PRD
needs `action`, `check` and `review` to leave the first two unchanged and all
kinds to count toward the third.

**The tree-scoped read lacks the fields.** `fleet::open_fleet` builds a
`Combined` whose items (`item()` in `fleet.rs`) carry identity, question,
raiser, machine, age, `waiting_on`, a lifecycle `kind` (open, carried,
settled-on-intent), links and anomalies, but no need kind and no options. Its
output is `{v, items, unread}` and the feature must keep that shape, adding
fields only. Note the name clash: the item's existing `kind` field already
means the question's lifecycle state.

**A workflow-less raiser can't read its settlements.** `questions::report`
gives `koto next` a `questions` array of answered, uncited questions, but only
through `koto next`, which needs a workflow, and it reports only answers with
outcome `answered`, never a withdrawal. `decisions open --at` lists open
questions only. No read takes a session name and returns each question it
raised with its state and outcome.

**The read's cost scales with the store.** Under the local backend,
`open_fleet` reads every session in the store and builds an `Index` over all
of them before filtering by tree membership, as every sibling open read does.
`tests/questions_cost.rs` holds `decisions open --person` and `decisions open
--at` to 5 seconds on a 1,000-session store in release builds and doesn't time
the `--person --at` form at all. The PRD sets the bound for the scoped read at
2 seconds for a tree of 50 sessions holding 200 open needs in a store that
also holds a second tree of that size, on the 2-vCPU runner the release suites
use, plus the existing 5-second bound at 1,000 sessions.

The design also has to keep the format open for a later feature that records
who settled a need: a settlement written now must keep its decision format
version when that feature adds fields.

## Decision Drivers

- **Extend, don't replace.** The scoped read stays `decisions open --person
  --at` and its subtree walk; the PRD forbids a second tree-scoped command and
  any workspace-wide read behind it. Existing output fields don't change name
  or meaning.
- **Old records read the same.** A question with no kind reads as `ask`, and
  every field returned today is unchanged in `decisions open` (all three
  forms), `decisions show` and `koto next`. An older koto reading a typed need
  must not misread it as something else.
- **Meaning is fixed at raise time.** The settling entry copies the meaning
  from the need; nothing at settle time can choose or change it. A settlement
  with options is by option only; free text is refused.
- **Raising never stops.** A need records and returns; the raiser's next tick
  advances as it would have without it.
- **The counts diverge on purpose.** Non-question kinds leave the
  `open_question` hold and the owner gate as they were, and every kind counts
  toward the limit of twenty. The reads that compute each must say which test
  they apply.
- **Stated cost.** 2 seconds for the scoped read on the 100-session two-tree
  store, 5 seconds on 1,000 sessions, release build, 2-vCPU runner, and the
  cloud backend's existing 3, 10 and 20 second deadlines with cuts named in
  `unread`.
- **Shared reader.** Every new field is parsed in `koto-session-reader` so
  other tools read what koto reads.
- **Room for who-settled.** No signature or format version change that a
  later who-settled feature would have to undo.
- **Small surface.** The PRD rules out a plain-text list; new CLI surface is
  kept to what the requirements name.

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
