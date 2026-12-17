---
schema: prd/v1
status: Draft
problem: |
  koto counts a settlement as the owner's only when an agent session shows
  harness evidence for it: a question-tool prompt or a typed turn, checked
  against that session's record. A program acting for the owner with no
  agent turn, such as a click in a desktop app or the owner's own script, has
  no such evidence, so it can't record the owner's act, and a session answer
  reads as an agent's and doesn't close a need waiting on the owner.
goals: |
  A program acting for the owner settles an open need by option in one call,
  and every read that reports the settlement says the owner settled it
  through a program, with the option, its meaning and the name the program
  gave. An agent's settlement of the same kind of need reads as the agent's,
  an agent calling the program's route is refused, and an agent's own settle
  stays cheap and measured.
upstream: docs/briefs/BRIEF-wo5-owner-settles.md
motivating_context: |
  Typed needs (koto pull request 997) give needs a kind, options and a
  meaning per option, and leave the settle route for a program acting for
  the owner, and the record of who settled, to a later feature. A desktop
  app that shows the owner what waits on them needs that route to act on a
  click without starting an agent.
---

# PRD: Owner settles a need through a program

## Status

Draft

## Problem Statement

A session raises a need to the owner, a question addressed to `person:<handle>`
with options, each carrying a meaning such as `confirmed`, `declined`,
`overturned` or `done`. Today koto closes such a need only with a person's
answer, and it records an answer as a person's only when an agent session
shows the evidence: the harness's question-tool call that put the question to
the person, or the turn the person typed into that agent's own session. koto
checks that evidence against the harness session's record on the machine and
signs the answer with the machine's key. Every route to the owner's
settlement runs through an agent's turn.

The owner doesn't always answer inside an agent's turn. A desktop app that
lists what waits on the owner, or a shell script the owner keeps for the
purpose, acts for the owner with no agent session around it. Such a program
can't record a person's answer, because it has no prompt or typed turn to
cite, and an answer recorded as a session's reads as an agent's and doesn't
close a need waiting on a person. So the owner's act through a program either
isn't recorded at all or is recorded as something it isn't.

That loses the fact a later reader most needs. A raiser woken by a
settlement, a coordinator checking what the owner decided, or the owner
auditing a run can't tell "the owner chose this" from "an agent chose this".
And since nothing marks a program's route as the owner's, nothing stops an
agent from taking it and having its own choice read as the owner's.

## Goals

The owner settles a need from whatever program they use, without an agent
turn in between, and the record says the owner did it through a program, with
the option they chose, what it means and the name the program gave itself.
The raiser reads that the same way whether niwa dispatched it or someone
started it by hand. A coordinator or the owner reading the run later sees,
need by need, which settlements were the owner's through a program, which
were the owner's through an agent's prompt or typed turn, and which were an
agent's. An agent that tries the program's route doesn't get its choice
recorded as the owner's. An agent settling a need it's allowed to settle does
so in one call whose cost is bounded and measured.

## User Stories

The brief's five journeys, at requirements altitude:

1. As the owner using a desktop app, when a worker niwa dispatched raises an
   action need ("run the migration on staging", options `done` and
   `can't do it`) and stops on an armed stop, I click `done` after running the
   migration, so that the worker wakes and reads the need settled by me,
   through a program, with meaning `done`.
2. As a developer running a session I started by hand, with niwa absent and
   no workflow, when that session raises a check need ("these three branches
   are stale", options `right` and `wrong`), I settle it with `wrong` from my
   own shell script, so that the session reads it settled by me through a
   program named by the script, meaning `overturned`, and keeps the branches.
3. As a worker that raised an ask to the owner and then found a decision
   record that answers it, I settle my own need by option, citing that
   record, so that I can move on, while the record shows my session settled
   it, never the owner.
4. As a worker that has waited a long time on the owner, if I call the
   program's settle route on my own need, koto refuses and names the route I
   may use, so that the need stays open for the owner and nothing is written.
5. As the owner auditing a finished run, I read every need the run raised
   with who settled it, so that I can find and check the settlements agents
   made.

## Requirements

### Terms

- **Program route**: the settle route this feature adds, for a caller acting
  for the owner outside any agent session.
- **Agent session**: a process koto observes as running inside an agent's
  harness session. The signals koto observes are the ones it already reads:
  an id-shaped harness session identifier and a koto anchor that names a
  readable anchor.
- **Settled by**: who a settlement reads as: the person through an agent's
  evidence (a prompt or typed turn, as today), the person through a program,
  or a session.
- **Armed stop** and **unarmed stop**: a session stopped with a wake set for
  the thing it waits on, and one stopped with nothing set to wake it.

### Functional

**R1. A program settles an open need by option.** A caller that koto doesn't
observe as an agent session settles a need with one koto command naming the
raising session, the need's id, the person the need waits on, the chosen
option's label and a name for the program. It needs no harness evidence, no
workflow and no agent session of its own.

**R2. Options only, meaning copied.** The program route settles only a need
that carries options. The label must be one the need offers, compared byte
for byte; free text is refused. The settlement records the label and the
meaning the need gives for it; no caller input sets the meaning.

**R3. Only an open need waiting on that person.** The program route refuses
a need that is closed, withdrawn, waiting on a session or anchor, or waiting
on a person other than the one named. Every need kind (ask, action, check,
review) and every `need` value (decision, credential, reserved-step) is
accepted, since the owner may settle any of them. A refusal writes nothing.

**R4. The record reads as the owner through a program.** The settlement
records the person's handle, that it was entered through a program, the
program's name exactly as given (opaque, bounded text that koto never
interprets), the option, the meaning and the time. Its settled-by value
differs from both a person's answer through an agent's evidence and a
session's settlement.

**R5. It closes the need as the owner's answer does.** On the machine where
it was recorded, a program-route settlement closes the need exactly as a
person's verified answer does today: the need leaves the open reads, the
open-question hold and the owner gate (for an ask), and the run's limit of
twenty, and koto rings the raiser, and the newest session continuing it, so
a raiser in an armed stop wakes.

**R6. Every settlement read says who settled.** Every read that reports a
need's settlement today (`koto next`'s questions report, the run read
`koto decisions raised`, `koto decisions show`, decision history, and
`koto decisions list` with its decider filter) reports the settled-by value,
and for a program-route settlement the program's name. A program-route
settlement never reads as verified person evidence from a prompt or typed
turn.

**R7. An agent calling the program route is refused.** When koto observes the
caller as an agent session, the program route refuses with an error naming
the signal it saw and the routes an agent may use instead, and writes
nothing. The need stays open.

**R8. An agent settles a need it may settle, by option, as itself.** A
raising session that may settle its own need under the existing rules (a
need waiting on a decision, settled with a basis the need accepts) may name
one of the need's options when it settles. The settlement records the option
and the meaning the need gives for it, and reads as settled by that session,
with the agent identity koto observed, never as the person's.

**R9. Same route for every raiser, no knowledge of the program.** The program
route, its record and its reads are the same for a need raised by a session
niwa dispatched and one raised by a session started by hand. koto reads no
file, variable or record specific to any program or workspace manager to
accept or record a program-route settlement.

**R10. Older koto degrades safely.** A koto release that predates this
feature, reading a program-route settlement, reads the need as still open or
the settlement as not counting. It never reads the settlement as a verified
person's answer from a prompt or typed turn, and never fails to read the
rest of the session.

### Non-functional

**R11. Bounded agent cost.** An agent's settle under R8 is one koto
invocation. Its standard output is at most 4 KiB. In a release build on the
2-vCPU release runner it finishes within 2 seconds on a store of 100
sessions holding 200 open needs, and within 5 seconds on the existing
1,000-session cost store. No harness permission prompt is part of it beyond
running koto itself.

**R12. Bounded program cost.** A program-route settle is one koto invocation
with the same output and time bounds as R11.

**R13. Nothing to set up on one machine.** On a single machine the program
route needs no key, token, trust entry or configuration that the owner
doesn't already have for koto.

**R14. Stated limits of the proof.** The documentation of the program route
says what a program-route settlement shows and what it doesn't: it records
that a caller koto didn't observe as an agent settled the need for the owner,
and it doesn't stop an agent that hides the signals koto reads.

## Acceptance Criteria

- [ ] A stand-in program, run with no harness session identifier and no koto
  anchor in its environment, settles an open ask raised by a session with a
  workflow, by option, in one command; `koto decisions show` on the need then
  reports it closed, settled by the person through a program, with the
  program's name, the option and the need's meaning for it. (R1, R4, R6)
- [ ] The same stand-in settles an action need raised by a session with no
  workflow; `koto decisions raised <session>` reports state `settled`, the
  option, meaning `done`, the settled-by value for a program and the
  program's name. (R1, R6, R9)
- [ ] The program route refuses, exit 2 and nothing written, for: a label the
  need doesn't offer; free text instead of a label; a need with no options; a
  closed need; a withdrawn need; a need waiting on a session; a need waiting
  on a different person. (R2, R3)
- [ ] A program-route settlement on a need with `need: credential` closes it.
  (R3)
- [ ] After a program-route settlement of an ask, the raiser's terminal tick
  is no longer held by it, the owner gate no longer lists it, and the run's
  open count toward the limit of twenty drops by one. (R5)
- [ ] A raiser waiting on a need with a wake set wakes when the program route
  settles it, and a superseded raiser's newest successor is rung too. (R5)
- [ ] With an id-shaped harness session identifier in the environment, the
  program route exits 2, names that signal and the routes an agent may use,
  and writes nothing; the need stays open. The same holds with a koto anchor
  naming a readable anchor and no harness identifier. (R7)
- [ ] A raiser that may settle its own decision need settles it with an
  option; `koto decisions show` reports it settled by that session, with the
  option and meaning, and the settled-by value is the session's, not the
  person's. (R8)
- [ ] `koto next`'s questions report, `koto decisions raised`, `koto
  decisions show`, history and `koto decisions list --decider` each give
  distinct settled-by values for three settlements of the same kind of need:
  one by a person's prompt, one through a program, one by the raiser's
  session. (R6)
- [ ] A need raised by a session started with the koto-skills session-start
  hook's anchor and one raised by a session with only a koto session name,
  no anchor, are settled by the same program-route command and produce
  records that differ only in their identities and times. (R9)
- [ ] No code path of the program route reads a niwa file, a niwa variable or
  a desktop-app file; a test with every `NIWA_` variable unset and set gives
  the same record. (R9)
- [ ] The previous koto release, reading a session that holds a program-route
  settlement, reads the need as open or the settlement as not counting, and
  reads the session's other decisions as before. (R10)
- [ ] A release-suite test times an agent's settle under R8 three times in a
  row on the 100-session store (2-second bound) and once on the
  1,000-session store (5-second bound), and checks the output is at most
  4 KiB. (R11)
- [ ] The same release-suite test times a program-route settle against the
  same bounds. (R12)
- [ ] On a fresh koto home with no `koto owner trust` run, the program route
  settles a need and the local reads count it. (R13)
- [ ] The CLI guide's section on the program route states what it shows and
  that it doesn't resist an agent hiding the signals koto reads. (R14)

## Out of Scope

- The desktop app, or any other program, and its changes. koto exposes the
  route; what calls it is not koto's concern.
- The window that shows needs to the owner. Listing needs is the scoped read
  typed needs adds.
- Strong proof of who settled. The owner chose simplicity over strength; a
  later feature can add proof without changing the route's shape.
- Typed needs' own rules: kinds, options, meanings, counting, the scoped read
  and the run read. This feature uses them and changes one thing only: a
  raiser's own settle may now name an option (R8), where typed needs records
  none.
- Permission grants and the hooks that act on a settled need. A settlement is
  a record; what a hook does with it belongs to the workspace manager.
- Settling a plain question with no options through the program route.

## Known Limitations

- The check that refuses an agent reads signals an agent can remove from its
  own environment. A program started from an agent's shell inherits them and
  is refused too, so such a program must clear them.
- A program-route settlement carries no harness evidence, so it proves less
  than a person's answer through a prompt or typed turn; the settled-by value
  keeps the two apart.
- Without the feature's support, an older koto doesn't count a program-route
  settlement, so a mixed-version setup sees the need as open there.

## Decisions and Trade-offs

**Refuse an agent rather than record it as an agent.** The brief allows
either. Recording it would let an agent's call close a need waiting on the
owner under the program's name, which is the act the feature exists to keep
apart. Refusal costs nothing for a real program and writes nothing to
misread. Chosen: refuse (R7).

**The program route records an answer, not a raiser's close.** Only an
answer rings the raiser, and a need waiting on a person closes only on a
person's answer. A program-route settlement is the person's answer entered a
different way, so it closes and rings as one (R5).

**Options only.** A need with options gives the settlement a meaning fixed
when the need was raised; a plain question would let a program write free
text as the owner's answer, which typed needs refuses for every route. Plain
questions keep their agent routes.

**Every need kind and `need` value.** The program acts for the owner, and
the owner may meet a credential or reserved-step need; refusing those would
push the owner back through an agent for the needs only they can meet.

**Three questions left to the design.** The exact form of the rule that
tells a program's call from an agent's (R7 fixes only that the signals koto
already reads are used), the session the settlement is recorded in, and
whether a settlement made on one machine counts for a raiser on another.
R13 constrains the last: whatever the design picks must work on one machine
with nothing set up.

## Downstream Artifacts

None yet.
