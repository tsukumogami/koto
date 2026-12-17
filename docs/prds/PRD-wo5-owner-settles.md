---
schema: prd/v1
status: In Progress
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
motivating_context: |
  Typed needs (koto pull request 997) give needs a kind, options and a
  meaning per option, and leave the settle route for a program acting for
  the owner, and the record of who settled, to a later feature. A desktop
  app that shows the owner what waits on them needs that route to act on a
  click without starting an agent.
absorbed:
  - docs/briefs/BRIEF-wo5-owner-settles.md
---

# PRD: Owner settles a need through a program

## Status

In Progress

Absorbed [BRIEF-wo5-owner-settles](docs/briefs/BRIEF-wo5-owner-settles.md); carried in Absorbed Brief.

## Absorbed Brief

Every route by which koto records a person's settlement runs through an
agent's turn: a question-tool prompt or a typed reply in that agent's own
session, checked against the harness record and signed with the machine's
key. A program acting for the owner, such as a desktop app showing what
waits on them or a script they run from a shell, has no such turn. It can't
record the owner's answer, and a session's answer reads as an agent's. So a
raiser woken by a settlement, a coordinator checking what the owner decided,
or the owner auditing a run can't tell "the owner chose this" from "an agent
chose this", and nothing stops an agent passing its own choice off as the
owner's by taking a program's route.

The outcome this feature exists for: the owner settles a need from whatever
program they use, with no agent turn in between, and every later reader
sees the owner settled it through a program, with the option and its
meaning. The raiser reads it the same way however it was started. An agent
taking the program's route doesn't get its choice recorded as the owner's,
and an agent settling a need it may settle does so at a measured, bounded
cost.

The journeys that frame it, carried as the User Stories below: the owner
clicks `done` in a desktop app on a dispatched worker's action need and the
worker wakes; a developer settles a hand-started session's check need with
`wrong` from a shell script; a worker settles its own ask on a basis the
rules accept and reads as itself; a worker trying the program's route is
refused with nothing written; the owner audits a run and finds the agents'
settlements. The boundary, carried as the Requirements, Out of Scope and
Decisions below: the route, its record and its reads are in, with three
questions left to the design; the calling programs, the owner's window,
strong proof of who settled, typed needs' own rules and permission grants
are out. How a decision's decider is recorded today is in
`docs/designs/current/DESIGN-decider-fallback.md`.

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

The five framing journeys at requirements altitude, plus two readers they
imply:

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
3. As a worker that raised an ask to the owner, labelled `release-default`,
   and then found the owner's earlier answer to another ask with the same
   label, I settle my own need by option, citing that answer, so that I can
   move on, while the record shows my session settled it, never the owner.
4. As a worker waiting on the owner, if I call the
   program's settle route on my own need, koto refuses, names the signal it
   saw and the routes an agent may use, so that the need stays open for the
   owner and nothing is written.
5. As the owner auditing a finished run, I read every need the run raised
   with who settled it, so that I can find and check the settlements agents
   made.
6. As a coordinator whose worker reports it moved on, I read the worker's
   needs and see that the owner settled the one that mattered through a
   program, not the worker itself, so that I can trust the worker's report.
7. As the author of a program that settles needs for the owner, when my
   program passes a name koto doesn't accept, a label the need doesn't
   offer, or runs from an agent's shell, I get a refusal that names the field
   or the signal, so that I can fix the call without reading koto's source.

## Requirements

### Terms

- **Program route**: the settle route this feature adds, for a caller acting
  for the owner outside any agent session.
- **Agent signals**: the two values koto already reads to place a decision in
  an agent session. The harness signal is a harness session identifier that
  passes koto's existing driver rule (1 to 128 characters from `A-Z a-z 0-9 .
  _ : -`). The anchor signal is a koto anchor variable naming an anchor the
  store holds. An unset, empty or malformed value is no signal, as koto
  treats it today.
- **Settled by**: who a settlement reads as. Three values: `person` (a
  person's answer through an agent's prompt or typed turn, as today),
  `person-program` (a person's answer through the program route) and
  `session` (a session's settlement or answer).
- **Armed stop** and **unarmed stop**: a session stopped with a wake set for
  the thing it waits on, and one stopped with nothing set to wake it.

### Functional

**R1. A program settles an open need by option.** A caller with neither agent
signal settles a need with one koto command naming the raising session, the
need's id, the person the need waits on, the chosen option's label and a name
for the program. It needs no harness evidence, no workflow and no agent
session of its own. A missing argument, an unknown session or an unknown need
id is refused with exit 2 and the existing error codes, and writes nothing.

**R2. Options only, meaning copied.** The program route settles only a need
that carries options. The label must be one the need offers, compared byte
for byte; any other text, including a label differing only in case or
whitespace, is refused. The settlement records the label and the meaning the
need gives for it. The route takes no meaning as input.

**R3. Only an open need waiting on that person.** The program route refuses
a need that is closed, withdrawn, waiting on a session or anchor, or waiting
on a person other than the one named, the handle compared byte for byte.
Every need kind (ask, action, check, review) and every `need` value
(decision, credential, reserved-step) is accepted, since the owner may settle
any of them. Every refusal exits 2, names the field at fault and writes
nothing.

**R4. The record reads as the owner through a program.** The settlement
records the person's handle, settled-by value `person-program`, the program's
name exactly as given, the option, the meaning, and the time koto took when
it wrote the record (never a time the caller supplies). The program's name is
1 to 128 bytes of UTF-8 holding no control character (C0 or C1), no
bidirectional override and no zero-width character; any other name is
refused on its field.

**R5. It closes the need as the owner's answer does.** On the machine where
it was recorded, a program-route settlement counts wherever a person's
verified answer counts today: the need leaves the open reads, the
open-question hold and the owner gate (for an ask) and the run's count toward
the limit of twenty, and it serves as the person's answer a raiser's settle
may cite as its basis. koto rings the raiser and the newest session
continuing it, as it does for a person's answer. A raiser on an armed stop
wakes; a raiser on an unarmed stop, or not running, isn't woken by anything,
and reads the settlement the next time it reads its needs. While the
settlement exists the raiser isn't pruned before it can read it, by the same
hold a person's answer gets today.

**R6. One settlement per need.** Once a settlement of a need is recorded,
every later settle of that need, by any route, is refused as a closed need
and writes nothing. When two settles race, exactly one is recorded and the
other is refused as a closed need.

**R7. Every settlement read says who settled.** `koto next`'s questions
report, the run read `koto decisions raised`, `koto decisions show` and
decision history report each settlement's settled-by value, and for
`person-program` the program's name. `koto decisions list --decider person`
lists both `person` and `person-program` settlements and each entry carries
its settled-by value. A `person-program` settlement never reads as
`person`, and its reading is `program`, never the verified or attested
reading a prompt or typed turn earns; `--decider session` lists neither
person value. The scoped read of open needs lists open needs only, so a settled
need leaves it as it does today.

**R8. An agent calling the program route is refused.** When either agent
signal is present, the program route exits 2 with an error whose field names
the signal it saw, whose message names the two routes an agent may use
instead (a person's answer through a prompt or typed turn, and the raiser's
own settle under R9), and writes nothing. The need stays open. The design may
add signals; it may not drop these two.

**R9. An agent settles a need it may settle, by option, as itself.** A
raising session settling its own need under the existing settle rule (the
need waits on a decision, not a credential or reserved step, and the settle
cites as basis an earlier answer, by the person the need waits on, to
another need with the same label) may name one of the need's options. The settlement records the
option, the meaning the need gives for it, the basis it cited, and the
decider fields a session's settlement records today; its settled-by value is
`session`. A label the need doesn't offer, free text on a need with options,
a need waiting on a credential or reserved step, a basis the rule doesn't
accept, and a closed need are each refused with exit 2, writing nothing.

**R10. Same route for every raiser, no knowledge of the program.** The program
route, its record and its reads are the same for a need raised by a session
niwa dispatched and one raised by a session started by hand. koto reads no
file, variable or record specific to any program or workspace manager to
accept or record a program-route settlement.

**R11. Older koto degrades safely.** The koto release before this feature,
reading a session that holds a program-route settlement, parses every entry
of the session and reads the need as still open; it never reads the
settlement as a `person` answer.

### Non-functional

**R12. Bounded agent cost.** An agent's settle under R9 is one koto
invocation whose standard output is at most 4 KiB. In a release build on the
2-vCPU release runner, under the local backend, each of three consecutive
runs finishes within 2 seconds on a store of 100 sessions in two trees
holding 200 open needs, and one run finishes within 5 seconds on the
1,000-session store the existing question cost tests build. The bounds are
asserted only in the release suite; debug builds check results, not time.

**R13. Bounded program cost.** A program-route settle meets the same output
and time bounds as R12.

**R14. Nothing to set up on one machine, either backend.** The program
route, its record and its reads behave the same under the local and the
cloud backend; R12's time bounds are measured under the local backend only. On a fresh koto home, with no
`koto owner trust` run and no configuration file, the program route settles
a need and the local reads count it.

**R15. Stated limits of the proof.** The CLI guide's section on the program
route contains three statements: that a `person-program` settlement records that
a caller without agent signals settled the need for the person, that it
carries no harness evidence, and that it doesn't stop an agent that removes
the agent signals from its own environment.

## Acceptance Criteria

- [ ] A stand-in program run with neither agent signal settles an open ask
  raised by a session with a workflow, by option, in one command; `koto
  decisions show` on the need reports it closed, settled-by `person-program`,
  with the handle, the program's name, the option, the need's meaning for it
  and a time no earlier than the command's start. (R1, R4, R7)
- [ ] The same stand-in settles an action need raised by a session with no
  workflow; `koto decisions raised <session>` reports state `settled`, the
  option, meaning `done`, settled-by `person-program` and the program's name.
  (R1, R7, R10)
- [ ] A missing label, an unknown raising session and an unknown need id are
  each refused with exit 2; the store's files are byte-identical before and
  after. (R1)
- [ ] The program route refuses with exit 2, the store unchanged, for each
  of: a label the need doesn't offer; the offered label with different case;
  the offered label with a trailing space; a need with no options; a closed
  need; a withdrawn need; a need waiting on a session; a need waiting on a
  different person; a handle differing only in case. (R2, R3)
- [ ] The program route has no argument that sets a meaning; passing one is
  a usage error with exit 2. (R2)
- [ ] Program-route settlements close one need of each kind (ask, action,
  check, review) and one need of each `need` value (decision, credential,
  reserved-step). (R3)
- [ ] A program name of 129 bytes, an empty name, and names holding a newline,
  a U+202E bidirectional override and a U+200B zero-width space are each
  refused with exit 2 on the name's field, the store unchanged; a 128-byte
  name is accepted and read back byte for byte. (R4)
- [ ] After a program-route settlement of an ask, the raiser's terminal tick
  is no longer held by it, the owner gate no longer lists it, and the raiser
  can raise one more need to the person at a count that was at the limit of
  twenty before the settle. (R5)
- [ ] A raiser's settle that cites a program-route settlement of another need
  with the same label as its basis is accepted. (R5)
- [ ] A raiser with a wake set wakes when the program route settles its need,
  and a superseded raiser's newest successor is rung too; a raiser with no
  wake set reads the settlement in `koto decisions raised` afterwards; a
  cleanup run after the settle doesn't remove the raiser. (R5)
- [ ] Two program-route settles of the same need started at once, and a
  program-route settle started at once with the raiser's settle, each end
  with exactly one recorded settlement and the other refused as a closed
  need; the test repeats each pair 20 times. (R6)
- [ ] A program-route settle followed by a second program-route settle, and
  a program-route settle followed by the raiser's settle, each have the
  second refused as a closed need with the store unchanged by it. (R6)
- [ ] For three needs of the same kind, settled one by a person's prompt
  answer, one through the program route and one by the raiser's settle,
  `koto next`'s questions report, `koto decisions raised`, `koto decisions
  show` and history report `person`, `person-program` and `session`
  respectively; the program-route one reads `program`. `koto decisions
  list --decider person` lists the first two, each with its value, and
  `--decider session` lists only the third. (R7)
- [ ] With a valid harness identifier in the environment, the program route
  exits 2 with the error field naming the harness signal and a message naming
  both agent routes, the store unchanged and the need open. With a koto
  anchor naming an anchor in the store and no harness identifier, the same,
  naming the anchor signal. With the harness identifier set to an empty
  string or to `abc def`, and the anchor variable naming an anchor the store
  doesn't hold, the settle succeeds. (R8)
- [ ] A raiser settles its own decision need with an option and a basis the
  rule accepts; `koto decisions show` reports settled-by `session`, the
  option, its meaning and the cited basis. The same settle is refused, store
  unchanged, with a label the need doesn't offer, with free text, on a need
  waiting on a credential, with a basis citing an answer by a person other than the one the need
  waits on, and
  on a closed need. (R9)
- [ ] A raiser started with the environment a niwa-dispatched worker carries
  (its `NIWA_` variables, a dispatcher anchor variable and an unattended run
  mode) and one started with none of them raise the same need; the same
  program-route command settles each, and the two records differ only in
  the raising session's name and id, the need's id and identity, and times.
  (R10)
- [ ] The program route's record is identical with every `NIWA_` variable
  unset and with them set. (R10)
- [ ] The previous koto release, reading a session holding a program-route
  settlement, lists the session's decisions without an unreadable entry and
  reports the need as open in `koto decisions open --at <raising session>`. (R11)
- [ ] A release-suite test times an agent's settle under R9 three consecutive
  times on the 100-session store, each within 2 seconds, and once on the
  1,000-session store within 5 seconds, and checks each output is at most
  4 KiB. (R12)
- [ ] The same release-suite test times a program-route settle against the
  same bounds. (R13)
- [ ] On a fresh koto home with no `koto owner trust` run and no
  configuration file, the program route settles a need and `koto decisions
  raised` reports it settled, under the local backend and under the cloud
  backend's test double. (R14)
- [ ] The CLI guide's program-route section contains the three statements R15
  lists. (R15)

## Out of Scope

- The desktop app, or any other program, and its changes. koto exposes the
  route; what calls it is not koto's concern.
- The window that shows needs to the owner. Listing needs is the scoped read
  typed needs adds.
- Strong proof of who settled. The owner chose simplicity over strength; a
  later feature can add proof without changing the route's shape.
- Typed needs' own rules: kinds, options, meanings, counting, the scoped read
  and the run read. This feature uses them and changes one thing only: a
  raiser's own settle may now name an option (R9), where typed needs records
  none.
- Permission grants and the hooks that act on a settled need. A settlement is
  a record; what a hook does with it belongs to the workspace manager.
- Settling a plain question with no options through the program route.
- A settlement reaching a raiser on another machine. Whether the design
  supports it is one of the three questions left to it; this feature
  requires only the single-machine case (R5, R14).

## Dependencies

This PRD builds on the typed-needs design in koto pull request 997, not yet
merged: need kinds, options with meanings, the `need` values, the run read
`koto decisions raised` and the scoped read of open needs are taken as that
design states them. Anything in it that changes before it lands is
re-checked against R2, R3, R7 and R9 before this feature's work starts.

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

**Refuse an agent rather than record it as an agent.** The framing allows
either. Recording it would let an agent's call close a need waiting on the
owner under the program's name, which is the act the feature exists to keep
apart. Refusal costs nothing for a real program and writes nothing to
misread. Chosen: refuse (R8).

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
tells a program's call from an agent's (R8 fixes only that the two agent
signals are among those it uses), the session the settlement is recorded in, and
whether a settlement made on one machine counts for a raiser on another.
R14 constrains the last: whatever the design picks must work on one machine
with nothing set up.

## Downstream Artifacts

None yet.
