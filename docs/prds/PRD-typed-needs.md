---
schema: prd/v1
status: Draft
problem: |
  A koto session that wants something from the owner can only raise a
  question, so an answer owed, an action, a check of an assumption and a
  review of a result all look alike, an option's meaning is only its label
  text, and every such want counts against the open-question gate. The owner
  has no read of what a session's tree wants from them beyond open questions.
goals: |
  A session raises a typed need with the owner's options and what each
  means, and keeps working. One read from a named session lists every need
  open at that session and below it, and nothing from another tree, within a
  stated time. A settlement reads back as its meaning, to a session with or
  without a workflow, and needs that aren't questions leave the open-question
  gate where it was.
upstream: docs/briefs/BRIEF-typed-needs.md
---

# PRD: Typed needs

## Status

Draft

## Problem Statement

An agent session in koto that wants something from the owner has one record
to write: a question, an `escalate` decision addressed to `person:owner`.
Its optional `need` subject says only whether the raiser can settle it
itself (`decision`, `credential`, `reserved-step`). Nothing says what kind of
thing is wanted. An answer the owner owes, an action only they can take, an
assumption the session would like checked and a result waiting for review
all read the same in `koto decisions open`.

Choices have no stated meaning. When the owner picks an option, koto stores
the option's label as the answer's text, so the raising session has to match
the label it wrote to learn whether its proposal was confirmed, declined or
overturned, or whether the action is done.

Every one of these wants is a question, so every one counts as one. A
session that only wants a result reviewed, and doesn't mean to stop, still
holds its session for the open-question check on its terminal tick, still
fails the owner gate (`decisions open --gate`), and still uses one of the
twenty open items its run may hold waiting on a person. Sessions either
under-report what they want or distort those counts.

The owner's side has the matching gap. What waits on the owner must be read
from one session and the sessions below it, never from the whole workspace.
koto already has that tree-scoped read for questions (`koto decisions open
--person owner --at <session>`), but its items don't say what kind of thing
is wanted or what the choices mean, and a session that runs no workflow has
no read of what became of the needs it raised. The waiting-on-owner work
needs typed needs settled before waits and stops can be built on them.

## Goals

- A session states what it wants from the owner as a typed need, with
  options and their meanings, and raising it never stops the session.
- The owner, or a program acting for them, reads in one read every need open
  at a named session and below it, with its kind and options, and nothing
  from another tree, within a time stated before the read is measured.
- A settlement reads back as what it meant, without label matching, to the
  raising session whether or not it runs a workflow.
- Needs that aren't questions leave the open-question gate where it was, and
  how every need counts against the limit of twenty is a stated rule.

## User Stories

- As an agent session partway through a workflow, I want to raise an ask
  with two options and their meanings and tick to my next step, so that the
  owner can confirm my default later without my session stopping.
- As the owner, or a program acting for the owner, I want to name the top
  session of a delivery run and read every need open there and below it,
  with its kind, raiser and options, and nothing from an unrelated run on
  the same machine, so that I can settle what that tree wants from me.
- As a raising session, with or without a workflow, I want to learn at my
  next look that a need was settled and what the chosen option meant (for
  example declined), so that I act on the meaning rather than on label text.
- As a coordinator with fifty dispatched sessions holding two hundred open
  needs, I want to read them all from my session between handing out units
  of work, within a known time, and to be told by what rule a session past
  twenty open items was listed or refused.
- As a workflow author whose template ends on the open-question check, I
  want an action, check or review need raised in my session to leave that
  check's result as it was, so that non-stopping needs don't hold or fail my
  workflow.

## Requirements

### Functional

- **R1. Need kinds.** A need has one kind from a closed set: `ask` (an
  answer or choice the owner owes), `action` (a step only the owner can
  take), `check` (an assumption the session wants confirmed or corrected) and
  `review` (a result the session wants looked at). A question raised without
  a kind reads as `ask` in every read, so existing questions and existing
  output are unchanged apart from the added field.
- **R2. Need body.** A need carries its kind, the existing question text,
  the recipient, and a list of one or more options. Each option has a label
  and a meaning, and may have a description. The existing `need` subject
  (`decision`, `credential`, `reserved-step`) and `label` keep their current
  rules and sit beside the kind.
- **R3. Settlement meanings.** An option's meaning is one of `confirmed`,
  `declined`, `overturned` or `done`. The design states which meanings each
  kind admits. The meaning is fixed when the need is raised and can't be
  changed by the settling entry.
- **R4. Refusing a malformed body.** A raise whose body breaks R1 to R3 (an
  unknown kind, no options, an option without a label or meaning, a meaning
  outside the set or outside its kind's set, two options with the same
  label, or a body over the existing size limits) is refused with exit 2,
  writes nothing, and names the offending field and the reason.
- **R5. Raising never stops.** Raising a need of any kind records it and
  returns. The session's next `koto next` advances as it would have without
  the need, and no state of the raising session waits on it.
- **R6. Settling by option.** When the owner settles a need by choosing one
  of its options through koto's existing answer routes, the recorded
  settlement carries the chosen option's label and its meaning, taken from
  the need as raised. Choosing a label the need doesn't offer is refused with
  exit 2 and writes nothing.
- **R7. Read-back in a workflow.** A raising session's `koto next` reports a
  settled need with its kind, the chosen option's label and its meaning, in
  the existing `questions` report, until a decision in the run cites it, as
  answers are reported today.
- **R8. Read-back without a workflow.** A session that runs no workflow
  reads, keyed by its own name, each need it raised (including in the
  sessions its run continues), whether it is open or settled, and for a
  settled one its kind, the chosen label, its meaning and when it was
  settled, with no label matching by the caller.
- **R9. The scoped read.** `koto decisions open --person <handle> --at
  <session>` lists every need of every kind that waits on that person and
  was raised at the named session or below it, and nothing raised in any
  other tree. Each item adds the need's kind and its options with their
  meanings beside the fields it carries today. The output keeps its shape,
  `{v, items, unread}`; fields are added, none renamed or removed, and
  `unread` keeps its rule that an empty list with an empty `unread` means
  nothing is waiting.
- **R10. The open-question gate.** Needs of kind `action`, `check` and
  `review` don't count as open questions: with or without them, the
  raiser's terminal-tick `open_question` result and the owner gate's verdict
  (`decisions open --person --at --gate`) are the same. An `ask` counts
  exactly as a question counts today.
- **R11. The limit of twenty.** Every need of every kind that waits on a
  person counts toward its run's limit of twenty, and a raise or pass-up that
  would make a twenty-first is refused as today, naming the limit. The read
  never refuses: it lists every open need, including those of a run already
  past twenty (one written before this rule, or reopened without a write),
  and marks each such run in its output as past the limit, naming the limit.
- **R12. Plain terminal list.** This feature ships no plain-text output of
  the read; `--format v1` JSON stays the only format.

### Non-functional

- **R13. Read time.** The scoped read from the topmost session of a tree of
  fifty sessions holding two hundred open needs, in a local store that also
  holds a second, unrelated tree of the same size, completes within 2
  seconds of wall clock for the CLI process on a release build with the
  local backend. The existing 5-second bound for the open reads on a
  1,000-session store also applies to the scoped read. The cloud backend's
  existing request, subtree and listing deadlines still apply, and a cut
  shows in `unread`, never as a shorter list.
- **R14. Extension, not replacement.** The scoped read is the existing
  `decisions open --person --at` read and its local subtree walk, extended.
  No second tree-scoped read is added, and no workspace-wide read is used to
  produce it.
- **R15. Shared reader.** The kind, options and meanings are readable through
  the shared session-reader crate as well as the CLI, so other tools read
  the same fields koto does.
- **R16. Open for who-settled.** The need body and the settlement entry leave
  room for a later rule about who settled (for example a settling program's
  identity) without a format version change for needs written now.

## Acceptance Criteria

- [ ] From an empty koto store, a throwaway session raises an `ask` with two
      options and their meanings, then its next `koto next` advances to its
      second state. `koto decisions open --person owner --at <session>` lists
      the ask with `kind: ask` and both options with their meanings, and no
      session in the store is stopped on it.
- [ ] Settling that ask by choosing one option is read back with that
      option's label and meaning; the raising session's next `koto next`
      reports the settlement with its meaning.
- [ ] A session that runs no workflow raises an ask, the ask is settled by
      option, and the session's read of its own needs reports it settled with
      the chosen meaning.
- [ ] Choosing a label the need doesn't offer is refused with exit 2 and
      writes nothing.
- [ ] Each malformed body listed in R4 is refused with exit 2, the response
      names the field and the reason, and the store holds no new decision.
- [ ] In a session whose workflow ends on the open-question check, raising an
      `action`, a `check` and a `review` need leaves the terminal tick's
      `open_question` result and the owner gate's verdict identical to a run
      without them; raising an `ask` changes both as a question does today.
- [ ] Two unrelated trees in one store, each a parent and a child that each
      hold one open need for the owner: the read from the first parent lists
      exactly that tree's two needs; the read from the first child lists only
      the child's need; neither read lists a need from the second tree.
- [ ] A release-build test builds two unrelated trees of fifty sessions each,
      holding two hundred open needs each, and the read from the first tree's
      top lists exactly its two hundred needs, with an empty `unread`, within
      2 seconds; debug builds check the counts only.
- [ ] With twenty needs of mixed kinds waiting on a person in one run, a
      twenty-first raise to a person is refused with exit 2 naming the limit.
- [ ] A run holding more than twenty open needs waiting on a person (set up
      by reopening, without a write past the limit) is listed in full by the
      read, and the output marks that run as past the limit of twenty.
- [ ] A question raised as it is today, with no kind, reads as `kind: ask`
      and every field it returned before is unchanged in `decisions open`
      (all three forms), `decisions show` and `koto next`.
- [ ] The scoped read is served by the existing `decisions open --person
      --at` command: its existing tests pass unchanged, its output keeps
      `{v, items, unread}`, and no new tree-scoped command is added.
- [ ] `decisions open --format text` (or any value other than `v1`) still
      exits 2.

## Out of Scope

- The settle route for a program acting for the owner and the rule for who
  settled. A later feature owns both; R16 keeps the body open for them.
- Declared waits and armed or unarmed stops. A wait is what a stopped
  session waits for, which is a later feature; a need never stops a session.
- Any change to the desktop client that shows needs. koto doesn't depend on
  it.
- Retiring the workspace-wide pending listing in the workflow skills;
  another piece of work owns it, and nothing here builds on it.
- A new or replacement tree-scoped read, and a plain-text list of the read
  (R12).
- Needs addressed to a session or anchor rather than a person. They stay
  questions as today and get no kind-specific behavior here.

## Known Limitations

- The scoped read's local cost grows with the whole local store, not only
  the tree, because the existing read scans every local session. R13 states
  the bound for a named store size; narrowing the scan is a design choice,
  not a requirement.
- `--at` must name a session in the local store, even under the cloud
  backend, as it does today.
- The read is only as current as the local store; a settlement given on
  another machine shows after the store syncs, as answers do today.

## Decisions and Trade-offs

- **The kind is a new field beside `need`.** `need` says whether the raiser
  can settle the want itself; the kind says what is wanted. Folding the
  kinds into `need` would have changed the meaning of a field existing
  readers already branch on. A question with no kind reads as `ask`, so
  nothing written today changes meaning.
- **Meanings are a closed set fixed at raise time.** A free-text meaning
  would bring back the label-matching problem one level down. Fixing it on
  the need, rather than on the settling entry, means the settler can't
  change what an option meant.
- **Only `ask` counts as an open question.** The brief requires non-question
  needs to leave the open-question gate alone; the research found two such
  gates (the terminal-tick `open_question` check and the owner gate), so the
  requirement names both. `ask` keeps today's behavior because it is
  today's question.
- **Every need to a person counts toward twenty.** The limit protects the
  person's attention, and an action or review waits on the person as much as
  an ask does. Exempting non-question needs would let a run put an unbounded
  list in front of the owner. The read itself never refuses, since a store
  can already hold a run past twenty without a write; it states the rule in
  its output instead.
- **The time budget is 2 seconds on a two-tree, 100-session store.** The
  sibling open reads are held to 5 seconds on a 1,000-session store; 2
  seconds on a tenth of that leaves headroom on a 2-core CI runner while
  still catching a read that grows badly with the number of needs. The
  design may tighten it after a measured run but not loosen it.
- **No plain-text list here.** The readers named so far are programs and
  workflow skills, which read JSON. A text format would be a second output
  contract to test and document; it can be added later without changing
  this one.
- **Extend the fleet read, don't add one.** The owner decided this read
  builds on `decisions open --person --at` and its local subtree walk. The
  research found that read already scopes by walked members and session ids,
  so the two-tree requirement is a test of what exists plus the new fields.

## Downstream Artifacts

- `docs/designs/DESIGN-typed-needs.md` (planned): how the kinds, options and
  meanings are stored, the read-back surface for a session with no
  workflow, and how the gate and the limit filter by kind.
