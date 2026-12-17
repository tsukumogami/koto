---
schema: prd/v1
status: In Progress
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
absorbed:
  - docs/briefs/BRIEF-typed-needs.md
---

# PRD: Typed needs

## Status

In Progress

Absorbed [BRIEF-typed-needs](docs/briefs/BRIEF-typed-needs.md); carried in Absorbed Brief.

## Absorbed Brief

The brief named in Status is folded into this section and its file was
removed when this PRD absorbed it; this section is the brief's framing, and
there is no separate file to look for.

The feature was framed before these requirements existed. A koto session
that wants something from the owner can only raise a question, so an answer
owed, an action, a check of an assumption and a review of a result look
alike, a chosen option means only its label text, and every such want counts
against the open-question gate and the run's limit of twenty. The owner's
read of what waits on them must come from one session and the sessions below
it, never from the whole workspace, and koto's tree-scoped read
(`decisions open --person owner --at <session>`) shows only questions. The
framed outcome: a session raises a typed need with the owner's choices and
what each means and keeps working; whoever names a session reads every need
open in its tree in one read, fast enough to be the normal way to ask what is
waiting; and a settlement reads back as its meaning, with or without a
workflow. The framing's four journeys (an agent raising an ask and going on,
the owner reading one tree and settling, a session learning what a
settlement meant, and a coordinator reading a fifty-session tree) are the
user stories below. The framing held in scope the kinds and their bodies,
settlement meanings, gate and limit counting, the extended read with a cost
bound, read-back, and a recorded decision on a plain terminal list; it put
out of scope the program settle route and who-settled, waits and stops, the
desktop client, retiring the workspace-wide pending listing, and any new or
replacement read. It pointed at `docs/guides/cli-usage.md` ("decisions
open", "needs and labels") and `docs/designs/DESIGN-decision-record.md` as
the material this extends.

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
  needs between them, I want to read them all from my session between
  handing out units of work, within a known time, and to see which runs hold
  more than twenty open needs and the rule that let the read list them.
- As a workflow author whose template ends on the open-question check, I
  want an action, check or review need raised in my session to leave that
  check's result as it was, so that non-stopping needs don't hold or fail my
  workflow.

## Requirements

### Terms

- A **run** is a session together with the sessions it continues, and the
  sessions that continue it, through `--continues ... --supersede`. It is
  the unit the limit of twenty already counts over; a tree of dispatched
  sessions is many runs, one per session.
- A **tree** is a session and every session below it, where "below" is what
  `decisions open --at` already follows: dispatched-by links, anchors and
  held-by links, at any depth.
- A need is **open** while it is in effect and no closing entry that counts
  targets it, by the test `decisions open` already applies.

### Functional

- **R1. Need kinds.** A need has one kind from a closed set: `ask` (an
  answer or choice the owner owes), `action` (a step only the owner can
  take), `check` (an assumption the session wants confirmed or corrected) and
  `review` (a result the session wants looked at). A question raised without
  a kind reads as `ask` in every read, so existing questions and existing
  output are unchanged apart from the added field. A kind is accepted only on
  a need whose recipient is a person (`person:<handle>`); a kind given with a
  session or anchor recipient is refused (R4).
- **R2. Need body.** A need carries its kind, the existing question text,
  the recipient, and a list of one to 64 options. Each option has a label of
  at most 128 bytes and a meaning, and may have a description. Labels are
  unique within a need, compared byte for byte. The existing `need` subject
  (`decision`, `credential`, `reserved-step`) and `label` keep their current
  rules and sit beside the kind. A question raised without a kind may carry
  no options, as today.
- **R3. Settlement meanings.** An option's meaning is one of `confirmed`,
  `declined`, `overturned` or `done`. Each kind admits these meanings:

  | Kind | Admitted meanings | What they mean |
  |------|-------------------|----------------|
  | `ask` | `confirmed`, `declined`, `overturned` | go ahead as proposed; don't; do something other than proposed |
  | `action` | `done`, `declined` | the owner took the step; the owner won't |
  | `check` | `confirmed`, `overturned` | the assumption holds; it doesn't |
  | `review` | `confirmed`, `declined`, `overturned` | accepted; send back for rework; replaced by the owner's own result |

  The meaning is fixed when the need is raised. The settling entry copies it
  from the need and has no way to set or change it.
- **R4. Refusing a malformed body.** A raise is refused with exit 2, writes
  nothing, and names the offending field and the reason in the refusal's
  existing `field` and message, when its body has: an unknown kind; a kind
  with a non-person recipient; a kind with no options; an option with no
  label or no meaning; a meaning outside R3's set or outside its kind's row;
  two options with the same label; more than 64 options; a label over 128
  bytes; or a body over the existing 16 KiB limit.
- **R5. Raising never stops.** Raising a need of any kind records it and
  returns. The session's next `koto next` advances as it would have without
  the need, and no state of the raising session waits on it.
- **R6. Settling by option.** A person settles a need that has options by
  choosing one, through koto's existing person-answer routes (`decisions
  answer --by person:<handle>` with `--prompt`, or with `--typed` and
  `--option`). The recorded settlement carries the chosen option's label and
  its meaning, copied from the need as raised. Choosing a label the need
  doesn't offer, answering such a need with free text (`--words`,
  `--words-file` or a `--text` answer) instead of an option, or answering a
  need that doesn't exist, is refused with exit 2 and writes nothing. The
  raiser's existing withdrawal still closes a need; it records no meaning,
  and the reads report it as withdrawn. When more than one settlement
  targets a need, the one in effect under koto's existing resolution is the
  one every read reports.
- **R7. Read-back in a workflow.** A raising session's `koto next` reports a
  settled need in the existing `questions` report, each element adding
  `kind`, the chosen `option` label and its `meaning`. It is reported on
  every call until a decision in the run cites the settlement in its
  `basis`, and not after, as answers are reported today.
- **R8. Read-back without a workflow.** A read, named by the design and
  taking one session name, lists each need raised in that session's run,
  open or settled, so that a session running no workflow learns what became
  of its needs. Each element carries the need's identity, `kind`, its state
  (`open`, `settled` or `withdrawn`) and, for a settled one, the chosen
  `option` label, its `meaning` and the settlement's time. A session that
  raised no need gets an empty list and exit 0. The caller never matches
  label text to learn a meaning.
- **R9. The scoped read.** `koto decisions open --person <handle> --at
  <session>` lists every open need of every kind that waits on that person
  and was raised in the named session's tree, and nothing raised outside it
  and nothing waiting on another person. Each item adds `kind` and
  `options` (each with its label, meaning and any description) beside the
  fields it carries today. The output keeps its shape, `{v, items,
  unread}`; fields are added, none renamed or removed, and `unread` keeps its
  rule that an empty `items` with an empty `unread` means nothing is
  waiting.
- **R10. The open-question gate.** Needs of kind `action`, `check` and
  `review` don't count as open questions: with or without them, the
  raiser's terminal-tick `open_question` retention result and the owner
  gate's verdict (`decisions open --person --at --gate`) are the same. An
  `ask`, with or without an explicit kind, counts exactly as a question
  counts today.
- **R11. The limit of twenty.** Every open need of every kind that waits on
  a person counts toward its run's limit of twenty, across every person
  handle. A raise to a person, or a pass-up to a person, that would make a
  run's twenty-first is refused with exit 2 naming the limit, as today, and
  a settled or withdrawn need frees its place. The read never refuses: it
  lists every open need, including those of a run already past twenty (one
  written by an older koto, or reopened without a write). Its output adds a
  top-level `limits` list with one entry per run in the tree holding more
  than twenty open needs waiting on a person, naming the run's newest
  session, its open count and `limit: 20`; the list is empty when no run is
  past the limit.
- **R12. Plain terminal list.** This feature ships no plain-text output of
  the read; `--format v1` JSON stays the only format.

### Non-functional

- **R13. Read time.** The scoped read from the topmost session of a tree of
  fifty sessions holding two hundred open needs (four per session, so no
  run passes twenty), in a local store that also holds a second, unrelated
  tree of the same shape, completes within 2 seconds of wall clock for the
  CLI process, release build, local backend, on the 2-vCPU runner koto's
  release test suites run on; each of three consecutive runs must meet it.
  The existing 5-second bound the sibling open reads meet on a
  1,000-session store also applies to the scoped read. The cloud backend's
  existing request, subtree and listing deadlines still apply, and a part
  of the tree they cut is named in `unread`, never dropped silently.
- **R14. Extension, not replacement.** The scoped read is the existing
  `decisions open --person --at` read and its local subtree walk, extended.
  No second tree-scoped command is added, and no workspace-wide read
  produces its items.
- **R15. Shared reader.** The kind, options and meanings, and a
  settlement's option and meaning, are readable through the shared
  session-reader crate as well as the CLI, so other tools read the same
  fields koto does.
- **R16. Open for who-settled.** A settlement written now keeps the same
  decision format version when a later feature adds fields about who
  settled it: readers built by this feature accept a settlement entry
  carrying fields they don't know and report the fields they do.

## Acceptance Criteria

Raising and reading:

- [ ] From an empty koto store, a throwaway session raises an `ask` to
      `person:owner` with two options (`confirmed`, `declined`), then its
      next `koto next` advances to its second state. `koto decisions open
      --person owner --at <session>` lists the ask with `kind: ask` and both
      options with their labels and meanings, and no session in the store is
      stopped on it.
- [ ] An `action`, a `check` and a `review` need raised in one session all
      appear in the scoped read with their kinds; a need raised to
      `person:other` doesn't appear in the read for `owner`.
- [ ] One need per kind with each admitted meaning in R3's table is
      accepted, and for each kind a meaning outside its row is refused.
- [ ] Each malformed body listed in R4 is refused with exit 2; the refusal's
      `field` names the offending field, and the store holds no new decision
      afterwards.
- [ ] A need raised with `need: credential`, a `label` and kind `action`
      reads back all three; settling it with `--outcome settled` by its
      raiser is refused as it is for any `credential` need today. An option
      with a description reads back with it.

Settling and read-back:

- [ ] Settling the ask by choosing one option through `--prompt`, and in a
      second need through `--typed ... --option`, records the chosen label
      and the meaning raised for it. The raising session's next `koto next`
      lists the settlement in `questions` with `kind`, `option` and
      `meaning`; it is still listed on the call after, and it is gone on the
      first call after a decision cites it in `basis`.
- [ ] Choosing a label the need doesn't offer, answering a need with options
      by `--words`, and answering a need id that doesn't exist each exit 2
      and write nothing.
- [ ] A session that runs no workflow raises two asks; one is settled by
      option and one stays open. R8's read of that session reports one
      `settled` with its `option`, `meaning` and time, and one `open`. After
      the session is superseded by a successor with `--continues ...
      --supersede`, the read of the successor still lists both. A session
      that raised nothing gets an empty list.
- [ ] A need its raiser withdraws reads `withdrawn` with no meaning in R8's
      read and leaves the scoped read.

Scoping and gates:

- [ ] Two unrelated trees in one store, each a parent and a child that each
      hold one open need for the owner: the read from the first parent lists
      exactly that tree's two needs; the read from the first child lists only
      the child's need; neither read lists a need from the second tree.
- [ ] In a session whose workflow ends on the open-question check, raising an
      `action`, a `check` and a `review` need leaves the terminal tick's
      `open_question` result and the owner gate's verdict identical to a run
      without them; raising an `ask` changes both as a question does today.

Limits and cost:

- [ ] With twenty open needs of mixed kinds waiting on persons in one run, a
      twenty-first raise to a person exits 2 naming the limit, and a pass-up
      of a session-addressed question from that run to a person exits 2 the
      same way. After one need is settled, the next raise succeeds.
- [ ] A run holding more than twenty open needs waiting on a person (set up
      by reopening, without a write past the limit) is listed in full by the
      read, and the read's `limits` list has one entry for that run with its
      count and `limit: 20`; in a tree with no such run, `limits` is empty.
- [ ] A release-build test builds two unrelated trees of fifty sessions each,
      four open needs per session, and the read from the first tree's top
      lists exactly its two hundred needs, with an empty `unread`, within 2
      seconds on each of three consecutive runs; debug builds check the
      counts only.
- [ ] The existing release-build cost test of the open reads on a
      1,000-session store also times the scoped read and holds it to 5
      seconds.
- [ ] Under the cloud backend with a child whose bucket reads stall past
      the subtree deadline, the scoped read still lists the reachable needs
      and names that child in `unread`.

Compatibility:

- [ ] A question raised as it is today, with no kind, reads as `kind: ask`
      and every field it returned before is unchanged in `decisions open
      --person`, `decisions open --at`, `decisions open --person --at`,
      `decisions show` and `koto next`, checked against output recorded
      before the change.
- [ ] The scoped read is served by the existing `decisions open --person
      --at` command: its existing tests pass unchanged, its output keeps
      `v`, `items` and `unread`, and the command list gains no new
      tree-scoped read.
- [ ] A test in the shared session-reader crate reads a need's kind,
      options and meanings, and a settlement's option and meaning, from a
      stored fixture.
- [ ] A settlement fixture carrying an extra field this feature doesn't know
      reads back through the CLI and the reader crate with its kind, option
      and meaning, under the same format version.
- [ ] `decisions open --format text` (or any value other than `v1`) still
      exits 2.

## Out of Scope

- The settle route for a program acting for the owner and the rule for who
  settled. A later feature owns both; R16 keeps the format open for them.
- Declared waits and armed or unarmed stops. A wait is what a stopped
  session waits for, which is a later feature; a need never stops a session.
- Any change to the desktop client that shows needs. koto doesn't depend on
  it.
- Retiring the workspace-wide pending listing in the workflow skills;
  another piece of work owns it, and nothing here builds on it.
- A new or replacement tree-scoped read, and a plain-text list of the read
  (R12).
- Typed needs addressed to a session or anchor. Questions to sessions and
  anchors stay as today, with no kind (R1).
- Expiry of a need. An open need stays open until it is settled or
  withdrawn, as a question does today.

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
- **Only `ask` counts as an open question.** The framing requires non-question
  needs to leave the open-question gate alone; the research found two such
  gates (the terminal-tick `open_question` check and the owner gate), so the
  requirement names both. `ask` keeps today's behavior because it is
  today's question.
- **A need with options settles only by an option.** A free-text answer to
  a need with options would have no meaning, which is exactly the gap the
  feature closes, so it is refused; the raiser can still withdraw.
- **Needs are addressed to persons only.** Sessions answering sessions have
  their own routes and no owner reads them; typing them adds nothing the
  owner sees.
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
  design may tighten it after a measured run but not loosen it. The
  acceptance tree holds four needs per session, so each run stays under the
  limit of twenty and the fixture is built by raising, not by reopening.
- **The meanings per kind.** The table in R3 gives each kind the meanings a
  settler of that kind of want would reach for, and no more; `done` belongs
  only to `action` because only an action is something the owner does.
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
