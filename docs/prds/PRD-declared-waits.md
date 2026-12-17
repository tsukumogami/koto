---
schema: prd/v1
status: Draft
problem: |
  A stopped agent session looks the same from outside whatever it waits for,
  and koto records no wait at all: not what the session stopped on, not
  whether anything will signal it, and not which of its open typed needs hold
  it up. Every tool that watches sessions has to guess, and a guess can't tell
  a stop that will end by itself from one that will sit until the owner looks.
goals: |
  A session records what it waits for as checkable items, by one command or
  by entering a workflow state that declares it. Any reader asks koto for a
  session's current wait and gets the items, whether the stop is armed, which
  open needs are blocking and which aren't, and whether the session is back at
  work, in one local read that needs no guessing.
upstream: docs/briefs/BRIEF-declared-waits.md
---

# PRD: Declared waits

## Status

Draft

## Problem Statement

One person runs many agent sessions and has to find out, for each one that has
stopped, whether it needs them. A session waiting on a CI run, one waiting on a
session it dispatched, one waiting on the owner's answer, one that finished and
wants its next instruction, and one that stopped with work left and nothing
coming all read as "idle". niwa's session watch and bunki's window can only
guess from the harness's view of the session and from transcripts, and neither
can tell a stop that something will end from one that nothing will.

koto holds no record that could settle this. It has a per-session wake signal
that some events ring (a request leg finishing, an answer to a decision, an
escalation to a session), and it has typed needs: what a session wants from a
person, written when the need arises, with the session free to keep working.
But nothing records that a session stopped, what it stopped on, or whether the
thing it stopped on will signal it. An open need says the owner owes
something; it doesn't say whether a session is stopped on it. A reader looking
at five open needs can't pick out the one holding a session up.

The only moment that information exists is when the session stops. If the
session doesn't write it down then, it's gone, and every reader goes back to
guessing. The readers that would use it are being built now: a check for
sessions that stop with nothing to wake them, a wake path for waits that have
no signal of their own, and the owner's window showing what each session waits
for.

## Goals

- The owner and the programs acting for them read any session's wait from koto:
  what it waits for as items a program can check, whether the stop is armed or
  unarmed, which open needs it is stopped on and which it moved past, and
  whether it is back at work.
- A workflow-driven session gets its wait recorded by entering a state whose
  template declares it, with no step by the agent.
- Waiting for the owner's next instruction is a recorded value, not a question
  the owner has to answer.

## User Stories

**A session stops and says what it waits for.** As an agent session that just
opened a pull request and has nothing to do until CI finishes, I want to record
a wait on the named checks and on the background task watching them, so that
the owner sees the stop as armed and leaves me alone, and a program checking
for stalled sessions doesn't flag me.

**A stop with nothing declared reads as unarmed.** As a program that checks
stopped sessions for faults, I want a session that declared nothing, or
declared a wait nothing will signal, to read as unarmed, so that I have a fact
to act on instead of a guess.

**A workflow state declares the wait on entry.** As the author of a
coordinator's workflow, I want to mark the state where it waits for the
sessions it dispatched, so that entering the state records the wait on those
sessions by name, with no declaring step in the agent's transcript.

**A need the session moved past becomes the one it stops on.** As the owner, I
want a need a worker raised and kept working past to read as non-blocking, and
the same need to read as blocking once the worker runs out of other work and
stops on it, so that I answer the needs that hold work up first.

**The topmost session waits for its next instruction.** As the owner, I want
the session at the top of a tree that finished its work to read as waiting for
my next instruction, so that I see it's done without finding an empty question
in my list.

**The session goes back to work.** As a program watching the fleet, I want a
session that was woken and started working to stop reading as waiting, and its
old wait to read as over, so that I don't wake it a second time.

**A keep-alive wake changes nothing.** As a program that sends a session a wake
only to keep it reachable, I want that wake to leave the session's wait as it
stood, so that a check for unarmed stops doesn't see a stop that never
happened.

## Requirements

### Functional

**The wait record**

- **R1. Declare.** A session records its wait with one koto command. A wait
  names one or more items. Each item has a kind from R4 and the target that kind
  requires. The command can be run by any koto session, including the anchor of
  a harness session that drives no workflow.
- **R2. One current wait.** A session has at most one wait in effect. Declaring
  a new wait replaces the one in effect, and the replaced wait reads as over,
  with the replacing declaration as the reason.
- **R3. Clear.** A session ends its own wait with one koto command, and the wait
  reads as over with that reason.

**Kinds and what ends them**

- **R4. First-release kinds.** koto accepts exactly these item kinds, and
  refuses any other at declaration with an error naming the accepted set:

  | Kind | Target | What ends it |
  |------|--------|--------------|
  | `checks` | a pull request or commit, plus the names of the checks | the checks finishing |
  | `session` | one or more koto sessions | each named session reaching a terminal state |
  | `need` | one or more typed needs, by identity | each need being settled or withdrawn |
  | `event` | a one-line description of an outside event | the event happening |
  | `time` | a timestamp | the time passing |
  | `task` | a background task the session started, by the harness's task id | the task ending |
  | `next-instruction` | none | the owner's next message to the session |

  `next-instruction` can't be combined with another item.
- **R5. Items koto can check.** For `session`, `need` and `time` items, the read
  reports whether each item is met, from koto's own records and clock. For
  `checks`, `event` and `task` items it reports `unknown`: koto doesn't query
  CI providers or the harness.
- **R6. Targets resolve.** A `session` item naming a session koto can't find,
  and a `need` item naming a need koto can't resolve or that is already settled
  or withdrawn, are refused at declaration.

**Armed and unarmed**

- **R7. Signals.** A declaration can name, per item, what will signal the
  session when that item is met: `task` (a background task the session started,
  which the harness wakes it on), `schedule` (a scheduled wake the session set),
  or `watcher` (a named outside program). The declaration records the signal as
  given; koto doesn't verify it.
- **R8. Signals koto provides.** A `session` item is signalled by koto: when a
  session named in a wait reaches a terminal state, koto rings the waiting
  session's wake signal. A `need` item is signalled by koto through the ring
  that settling a need already sends the raiser. A `task` item is signalled by
  the harness. A `next-instruction` wait is signalled by the owner's message.
  These items need no signal named.
- **R9. Armed.** A wait in effect is armed when at least one of its unmet items
  has a signal under R7 or R8. A session with no wait in effect, and a session
  whose wait has no such item, read as unarmed. The read gives the reason in
  closed words: `none-declared`, `no-signal`, or the signal that arms it.

**Typed needs: blocking and non-blocking**

- **R10. Blocking is read from the wait.** An open need is blocking when the
  wait in effect on the session that raised it names it in a `need` item, and
  non-blocking otherwise. No separate mark is stored.
- **R11. Moving between the two.** Declaring a wait that names a need the
  session raised earlier makes that need blocking from that point; a wait that
  stops naming it, or the wait's end, makes it non-blocking again.
- **R12. Needs in the read.** The read of a session lists every open typed need
  it raised, each with its identity, its need kind, and its blocking mark.

**Next instruction**

- **R13. A value, not a question.** Declaring a `next-instruction` wait creates
  no decision, raises no need, adds nothing to the owner's open list or to the
  run's limit on questions to a person, and doesn't hold any gate.

**Template marker**

- **R14. State declares a wait.** A workflow template can mark a state with the
  wait it represents, using the kinds in R4. Targets can come from the session's
  variables, its context, or the children the state dispatched.
- **R15. Recorded on entry, refreshed on ticks.** Entering a marked state
  records that wait for the session, and every `koto next` that leaves the
  session in that state records it again. Neither needs an agent step beyond the
  tick.
- **R16. Leaving ends it.** Leaving a marked state ends the wait it recorded,
  with the transition as the reason.
- **R17. Compile check.** A template whose marker names a kind outside R4, or
  omits a target the kind requires, fails to compile with an error naming the
  state.
- **R18. Unmarked templates unchanged.** A template that uses no marker compiles
  to the same output, and hashes the same, as before this feature.

**Marking a wait over**

- **R19. Back at work.** A wait in effect reads as over from the session's first
  action after it was recorded. An action is a koto write by that session (a
  tick, a context write, a decision, a new declaration) or a tool call by the
  harness session the koto plugin's hooks observe. The over record carries the
  time and the reason in closed words.
- **R20. Turns that act on nothing.** A turn in which the session makes no tool
  call and no koto write leaves the wait in effect, unchanged. A wake sent only
  to keep the session reachable is such a turn.
- **R21. Background task.** A background task the session started is a wait
  item (`task`) and a signal (R7). A session that stops while its own task runs
  and declares a wait naming the task reads as armed.

**The read**

- **R22. Read by session.** One koto command returns, for a named koto session,
  whether a wait is in effect, its items with their met state, its signals,
  whether it is armed and why, when and how it was recorded (declared, or the
  template state that recorded it), when and why it ended if it did, and the
  needs list from R12.
- **R23. Read by harness session.** The same read accepts a harness session id
  and returns the wait of the koto session that harness session last recorded a
  wait on, following the anchor's successors.
- **R24. Machine-readable.** The read has a JSON form with a version field.
  Fields are only added within a version.

### Non-functional

- **R25. Local and fast.** The read touches only the local koto store, makes no
  network call, and returns in under 1 second for a session with 10,000 events.
- **R26. Shared reader.** A program that links koto's shared reader crate can
  compute the same read as the command, without running koto.
- **R27. Additive storage.** Existing sessions read as having no wait in effect,
  existing event logs stay readable by older koto, and no schema version
  changes.
- **R28. Cheap on every tool call.** The work R19 adds to a tool call costs no
  more than one file read when the session has no wait in effect.

## Acceptance Criteria

- [ ] A session declares a wait with a `checks` item and a `task` signal; the
      read shows the item, the signal, `armed: true` with reason `task`, and the
      declaration as its source. (R1, R7, R9, R22)
- [ ] Declaring a second wait makes the first read as over with reason
      `replaced`; clearing makes the second read as over with reason
      `cleared`. (R2, R3)
- [ ] Declaring an item of kind `nap` is refused with an error listing the seven
      accepted kinds; `next-instruction` combined with a `time` item is
      refused. (R4)
- [ ] A `session` item naming a missing session is refused; a `need` item naming
      a settled need is refused. (R6)
- [ ] A wait on a `time` item reads `met: false` before its timestamp and
      `met: true` after; a `checks` item reads `met: unknown`. (R5)
- [ ] A session with no wait reads `armed: false`, reason `none-declared`. A
      session whose only item is `checks` with no signal reads `armed: false`,
      reason `no-signal`. (R9)
- [ ] A throwaway template state marked as waiting on the session it dispatched:
      after `koto next` enters it, the read shows the wait with that state as its
      source, and the agent ran no other command. When the dispatched session
      finishes, the waiting session's wake signal is rung. (R8, R14, R15)
- [ ] Ticking again in the marked state after a context write ended the wait
      records it again; transitioning out ends it with reason `transition`.
      (R15, R16, R19)
- [ ] A template marker with an unknown kind fails to compile naming the state;
      an existing template without markers compiles to a byte-identical output.
      (R17, R18)
- [ ] A session raises need A and later need B, then declares a wait on B: the
      read lists B as blocking and A as non-blocking. Declaring a wait on A and B
      makes A blocking too. Clearing the wait makes both non-blocking. (R10, R11,
      R12)
- [ ] A `next-instruction` wait reads as that value, armed with reason
      `owner`; the owner's open list and the run's person limit are unchanged,
      and no decision was written. (R13)
- [ ] After a wait is declared, a koto context write by the session makes the
      next read show the wait over with reason `activity`; in a separate run, a
      tool call observed by the plugin hook does the same. (R19)
- [ ] A turn that makes no tool call and no koto write, such as a keep-alive
      wake, leaves the read unchanged. (R20)
- [ ] A wait whose only item is a `task` reads armed with reason `task`. (R21)
- [ ] The read by harness session id returns the same wait as the read by the
      koto session name it resolves to, including after an anchor successor.
      (R23)
- [ ] The read's JSON carries a version field; a session created before this
      feature reads as no wait in effect. (R24, R27)
- [ ] The read of a session with 10,000 events returns in under 1 second on the
      CI runner, with networking disabled. (R25)
- [ ] A test linking only the shared reader crate computes a read equal to the
      command's JSON. (R26)
- [ ] With no wait in effect, the hook's added work on a tool call is at most
      one file read, shown by a test that counts it. (R28)

## Out of Scope

- **Noticing unarmed stops across the fleet, and pushing those sessions.** This
  feature writes the record; a check that reads it and acts is separate work.
- **Waking a session when its wait is met.** koto rings its wake signal where
  R8 says; turning a ring, a passed time, a finished CI run or an outside event
  into a turn for the harness session is a wake path built on this record.
- **Checking CI or outside events for the session.** koto records `checks` and
  `event` items and their named signal; it doesn't poll a CI provider.
- **Sessions cut off by a usage limit, a failed request or a dead process.**
  They didn't end their turn, so they declared nothing; niwa's session watch
  owns them.
- **Whether a session is interactive.** A reader combines that with this record
  to decide whether an unarmed stop is a fault.
- **A session that ended its turn normally with nothing declared.** It reads as
  unarmed here; deciding what to do about it belongs to the stalled-session
  check and its push.
- **Converting shirabe's workflow templates to the marker.** This feature
  provides the marker; templates adopt it afterwards.
- **How the owner's window shows waits.** bunki reads the record and owns its
  display.

## Known Limitations

- A signal named under R7 is taken at the declaring session's word. koto can't
  see whether a background task is still running or a watcher still watches; a
  reader that can (niwa sees the harness's in-flight tasks) can cross-check.
- R19's tool-call path needs the koto plugin's hooks in the harness session. A
  session without them ends its wait only by a koto write, so one that goes
  back to work without touching koto keeps reading as waiting.
- A session that declares its wait and then makes another tool call before its
  turn ends has ended that wait by R19, and reads as unarmed. Declaring must be
  the last act of the turn; the koto skills say so.
- Armed means at least one unmet item has a signal. A session woken by one item
  while another is still unmet has to declare again before it stops.

## Decisions and Trade-offs

**Blocking is read from the wait, not stored on the need.** A stored mark on
each need would be a second record of the same fact, written by a different
command, and the two could disagree after a crash between the writes. Reading
it from the wait in effect keeps one source and makes the move between blocking
and non-blocking a side effect of declaring a wait, which the session does
anyway when it stops. The cost is that a reader of a need has to read the
raiser's wait too; R12 puts both in one read.

**koto doesn't check pull request or CI waits as met.** The alternatives were
koto polling the CI provider on reads, or a koto-side watcher. Either puts a
network call and provider credentials into koto's read path, which R25 rules
out and which the readers' time budgets (niwa asks within seconds, bunki within
three) can't absorb. The session, or the program it names as the signal,
watches the checks; koto records what is watched and by whom.

**A wait is marked over by the session's next action, not by a turn start.**
koto sees no turn start, and a hook on every prompt was rejected elsewhere in
this workspace because sessions dispatched before it existed don't have it and
its ordering is unverified. A koto write or a tool call after the declaration
is something koto already sees or can see through its existing tool-call hook,
and it means the session is working. A keep-alive wake makes no tool call, so
it leaves the wait alone (R20), which answers the question of whether such a
wake disturbs the record.

**A background task is both a kind of wait and a signal.** A session that
stops while its own task runs is not stalled: the harness wakes it when the
task ends. Making `task` an item kind covers the session that waits on the task
itself (a long build), and making it a signal covers the session whose task
watches something else (CI). Both read as armed, which is what a stalled-session
check needs to leave such a session alone.

**A kind that nothing can end is refused, and every kind names its end.** The
first release's seven kinds each have an end in R4. An open-ended wait ("until
further notice") has no item a program can check and no event a wake path can
listen for, so it isn't accepted; `next-instruction` is the one wait on a
person's initiative, and it ends with their message.

**The next instruction is a wait value.** Opening a question would put an item
in the owner's list that asks nothing, hold the tree's root gate, never expire,
and use one of the run's slots for questions to a person. A wait value carries
the same fact with none of those costs.

**Template waits are re-recorded on every tick in the state.** Recording only
on entry would lose the wait the first time the agent did anything in the
state, because R19 ends it. Re-recording on each tick makes the tick, which is
the agent's last act before stopping in a waiting state, the act that leaves
the wait in effect.

**The event's shape and the marker's syntax are left to the design.** They are
how-questions; this document fixes what the record must say and how it behaves.
