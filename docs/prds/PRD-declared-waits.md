---
schema: prd/v1
status: Done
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
absorbed: docs/briefs/BRIEF-declared-waits.md
---

# PRD: Declared waits

## Status

Done

Absorbed [BRIEF](docs/briefs/BRIEF-declared-waits.md); carried in Absorbed Brief.

## Absorbed Brief

**Why this exists.** One person runs many agent sessions, and every stopped
session reads as "idle" whatever it waits for: CI, a session it dispatched,
the owner's answer, the owner's next instruction, or nothing at all. The tools
that watch sessions can only guess, and a guess can't tell a stop that will end
by itself from one that will sit until the owner looks. That second
distinction matters most when nobody is watching: a stop with nothing set up
to wake it is a fault that holds work up. Typed needs record what a session
wants from a person, but an open need doesn't say whether a session is stopped
on it, so a reader can't pick out the need holding work up from the ones a
working session raised and moved past. The only moment the information exists
is when the session stops.

**The outcome.** For any stopped session, the owner and the programs acting for
them read from koto what it waits for as checkable items, whether the stop is
armed or unarmed, which open needs it is stopped on and which it moved past,
and that it went back to work. A workflow-driven session gets this by entering
a state whose template declares the wait, and waiting for the owner's next
instruction is a value, not a question. The owner's window, a check for
unarmed stops, and a wake path each read this record; each is its own piece of
work.

**Boundary.** In: the record, its kinds and which are armed, the blocking mark
on typed needs, the next instruction as a value, a template marker, and how
background tasks and keep-alive wakes are treated. Out: noticing or pushing
unarmed stops, waking sessions, cut-off sessions, interactive mode, converting
shirabe templates, and bunki's display. The User Stories and Out of Scope
sections below carry the journeys and the out-list in full.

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
stops on it, until it's answered or the worker says that it no longer holds the
work up, so that I answer the needs that hold work up first.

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

**A program reads by harness session.** As niwa or bunki, which know a session
by its harness session id and not by a koto session name, I want to read its
wait by that id, so that I don't have to know which koto session it drives.

## Requirements

### Functional

**The wait record**

- **R1. Declare.** A session records its wait with one koto command. A wait
  names one or more items. Each item has a kind from R4 and the target that kind
  requires. Any koto session can declare, including the anchor of a harness
  session that drives no workflow. A session declares only its own wait; a
  declaration aimed at another session is refused.
- **R2. One current wait.** A session has at most one wait in effect. Declaring
  a new wait replaces the one in effect, which reads as over with reason
  `replaced`.
- **R3. Clear.** A session ends its own wait with one koto command, and the wait
  reads as over with reason `cleared`. Clearing when no wait is in effect
  succeeds and changes nothing.

**Kinds and what ends them**

- **R4. First-release kinds.** koto accepts exactly these item kinds, and
  refuses any other at declaration with an error naming the accepted set:

  | Kind | Target | Met when |
  |------|--------|----------|
  | `checks` | a pull request or commit, plus the names of the checks | the checks finish |
  | `session` | one or more koto sessions | each named session reaches a terminal state |
  | `need` | one or more open typed needs the declaring session raised, by identity | each need is settled or withdrawn |
  | `event` | a one-line description of an outside event | the event happens |
  | `time` | a timestamp | the time passes |
  | `task` | a background task the session started, by the harness's task id | the task ends |
  | `next-instruction` | none | the owner sends the session a message |

  A missing or malformed target is refused with an error naming the item.
  `next-instruction` can't be combined with another item.
- **R5. Met state.** Each item reads `met` as `true`, `false` or `unknown`.
  `session`, `need` and `time` items read `true` or `false` from koto's own
  records and clock. `checks`, `event`, `task` and `next-instruction` items read
  `unknown`: koto doesn't query CI providers or the harness. `unknown` counts as
  unmet everywhere in this document.
- **R6. Targets resolve.** A `session` item naming a session koto can't find is
  refused. A `need` item naming a need koto can't resolve, one already settled or
  withdrawn, or one another session raised, is refused. A `session` item already
  terminal and a `time` item already past are accepted and read as met. koto
  doesn't validate a `task` id.

**Armed and unarmed**

- **R7. Named signals.** A declaration can name, per item, what will signal the
  session when that item is met: `task` (a background task the session started,
  which the harness wakes it on), `schedule` (a scheduled wake the session set),
  or `watcher` with a name (an outside program). koto records the signal as
  given and doesn't verify it.
- **R8. Built-in signals.** Some items are signalled without a named signal:
  - `session`: when a session named in a wait reaches a terminal state, koto
    rings the waiting session's wake signal.
  - `need`: settling or withdrawing the need rings the raiser, which R4 makes the
    waiting session.
  - `task`: the harness wakes the session when its task ends.
  - `next-instruction`: the owner's message is the signal.
- **R9. Armed.** A wait in effect is armed when at least one unmet item has a
  signal under R7 or R8. The read gives `armed` as true or false and one reason
  from this closed set:

  | Reason | armed | When |
  |--------|-------|------|
  | `none-declared` | false | no wait is in effect |
  | `no-signal` | false | no unmet item has a signal |
  | `all-met` | false | every item reads `met: true` |
  | `koto` | true | an unmet `session` or `need` item |
  | `task` | true | an unmet `task` item, or an unmet item whose named signal is `task` |
  | `schedule` | true | an unmet item whose named signal is `schedule` |
  | `watcher` | true | an unmet item whose named signal is `watcher` |
  | `owner` | true | a `next-instruction` wait |

  When several reasons apply, the first in table order among the armed rows
  wins.

**Typed needs: blocking and non-blocking**

- **R10. Blocking is read from the waits.** An open need is blocking once a
  wait on the session that raised it named it in a `need` item, until the
  session takes that back (R11). No separate mark is stored: the read derives
  it from the recorded waits and their ends.
- **R11. Moving between the two.** Declaring a wait that names a need the
  session raised earlier makes that need blocking from that point. These make
  it non-blocking again: a later wait the session itself declares without the
  need; the session clearing a wait of its own; and, for a need a template
  state's marker named, leaving that state. A marker that comes to name another
  need while the session stays in the state adds that one and keeps the first
  blocking. The wait's end alone does not make a need non-blocking,
  whatever its reason. Nothing a host program records or clears does either.
  When koto can't tell whether an open need is blocking, the read says so
  instead of guessing.
- **R12. Needs in the read.** The read of a session lists every open typed need
  it raised, each with its identity, its need kind, and its blocking mark.

**Next instruction**

- **R13. A value, not a question.** Declaring a `next-instruction` wait writes
  no decision and raises no need. It adds nothing to the owner's open list or to
  the run's count of questions to a person, and no gate evaluation (the open
  question hold, the owner gate, or any template gate) reads it.

**Template marker**

- **R14. State declares a wait.** A workflow template can mark a state with the
  wait it represents: the items, their targets and their named signals, using
  R4 and R7. Targets can come from the session's variables, its context, or the
  children the state dispatched.
- **R15. Recorded on entry, refreshed on ticks.** Entering a marked state
  records that wait for the session, with the state as its source. Every
  `koto next` that leaves the session in that state records it again, replacing
  what is in effect, unless the agent declared a wait of its own since the
  session entered the state; that declaration stays. A tick that errors records
  nothing.
- **R16. Leaving ends it.** Leaving a marked state, by a transition or a rewind,
  ends the wait it recorded with reason `transition`.
- **R17. Compile check.** A template whose marker names a kind outside R4, a
  signal outside R7, or omits a target the kind requires, fails to compile with
  an error naming the state.
- **R18. Unmarked templates unchanged.** A template that uses no marker compiles
  to the same output, and hashes the same, as before this feature.

**Marking a wait over**

- **R19. Back at work.** A wait in effect reads as over, with reason `activity`,
  from the session's first action after it was recorded. An action is either:
  - a koto write by that session other than one that records or clears a wait
    (so a declaration, a clear, and a tick that records under R15 aren't
    actions), or
  - a tool call by the harness session, observed by the koto plugin's hooks,
    that doesn't run koto. koto commands are judged by the first rule only. A
    tool call a subagent of that session makes is not an action of the session:
    it may be waiting for just that work.

  Read-only koto commands, including the read in R22, are not actions.
- **R20. Turns that act on nothing.** A turn in which the session makes no tool
  call and no koto write leaves the wait in effect, unchanged. A wake sent only
  to keep the session reachable is such a turn.
- **R21. Session ends.** When the waiting session reaches a terminal state, its
  wait reads as over with reason `session-ended`.
- **R22. Over reasons.** A wait ends with exactly one reason from this closed
  set: `replaced` (R2), `cleared` (R3), `transition` (R16), `activity` (R19),
  `session-ended` (R21). A wait whose items are all met stays in effect, armed
  false with reason `all-met`, until one of these ends it. Nothing expires a
  wait by time.
- **R23. Background task.** A background task the session started is both an
  item kind (`task`) and a signal (R7). A session that stops while its own task
  runs and declares a wait naming the task reads as armed.

**The read**

- **R24. Read by session.** One koto command returns, for a named koto session:
  whether a wait is in effect; its items with their met state; their signals;
  `armed` and its reason; when it was recorded and its source (`declared`, or
  the template state that recorded it); when and why it ended, if it did; and
  the needs list from R12. An unknown session name is an error naming it.
- **R25. Read by harness session.** The same read accepts a harness session id.
  It returns the wait of the koto session that harness session most recently
  recorded a wait on, across every anchor koto opened for that harness session.
  A harness session id that recorded no wait reads as no wait in effect, reason
  `none-declared`. One koto has no anchor for is an error naming it.
- **R26. Machine-readable.** The read has a JSON form with a version field.
  Fields are only added within a version.
- **R32. Hook presence.** The read says, for each wait, whether the koto
  plugin's hook was seen in the harness session that recorded it: `seen` when
  the hook fired on the tool call that recorded the wait, `unseen` otherwise,
  including a wait recorded with no harness session. A reader treats a wait
  whose hook is `unseen` as "can't tell" for armed and for blocking: never as
  a trusted armed stop, and never as a trusted blocking mark. Nothing expires
  such a wait.

### Non-functional

- **R27. Local and fast.** The read touches only the local koto store, makes no
  network call, and returns in under 1 second for a session with 10,000 events.
- **R28. Shared reader.** A program that links koto's shared reader crate (the
  read-only library koto already publishes for other tools) computes the same
  read as the command, given the same current time.
- **R29. Additive storage.** Sessions created before this feature read as no wait
  in effect. The event log's schema version stays at its current value, and the
  previous koto release reads a log holding wait records without error.
- **R30. Cheap on every tool call.** When the session has no wait in effect, the
  plugin hook adds at most one file-system call to each tool call, and starts
  one short process to read its input.
- **R31. Skills.** The koto-user, koto-author and koto-adhoc skills document
  declaring, clearing and reading a wait, the template marker, and that a
  declaration must be the session's last act before it stops.

## Acceptance Criteria

Declaring, replacing, clearing

- [ ] A session declares a wait with a `checks` item and a `task` signal; the
      read shows the item with `met: unknown`, the signal, `armed: true` with
      reason `task`, and source `declared`. (R1, R5, R7, R9, R24)
- [ ] An anchor with no workflow declares an `event` item with a `watcher`
      signal named `ci-bot`; the read shows `armed: true`, reason `watcher`, and
      the watcher's name. (R1, R4, R7)
- [ ] A declaration aimed at another session is refused. (R1)
- [ ] Declaring a second wait makes the first read as over with reason
      `replaced`; clearing makes the second read as over with reason `cleared`;
      clearing again exits 0 and changes nothing. (R2, R3, R22)
- [ ] Declaring an item of kind `nap` is refused with an error listing the seven
      accepted kinds; a `time` item with no timestamp is refused naming the
      item; `next-instruction` combined with a `time` item is refused. (R4)
- [ ] A `session` item naming a missing session is refused; a `need` item naming
      a settled need, and one naming another session's open need, are refused. A
      `session` item naming an already terminal session is accepted and reads
      `met: true`. (R6)

Met state and armed

- [ ] A `time` item reads `met: false` before its timestamp and `met: true`
      after; a `need` item reads `met: false`, then `met: true` once the need is
      answered; a `session` item reads `met: true` once the session finishes.
      (R5)
- [ ] A session with no wait reads `armed: false`, reason `none-declared`. A wait
      whose only item is `checks` with no signal reads `armed: false`, reason
      `no-signal`. A wait whose only item is a past `time` reads `armed: false`,
      reason `all-met`, and stays in effect. (R9, R22)
- [ ] A `time` item with a `schedule` signal reads armed with reason
      `schedule`. A wait whose only item is a `task` reads armed with reason
      `task`. (R7, R9, R23)
- [ ] A wait on a `session` item reads armed with reason `koto`; when the named
      session finishes, the waiting session's wake file gains a line. A wait on
      a `need` item: answering the need adds a line to the waiting session's
      wake file. (R8)

Blocking needs and next instruction

- [ ] A session raises need A and later need B, then declares a wait on B: the
      read lists A and B with identity and need kind, B blocking and A
      non-blocking. Declaring a wait on A and B makes A blocking too. Clearing
      the wait makes both non-blocking. (R10, R11, R12)
- [ ] A session declares a wait on an open need. After a subagent's tool call
      the read shows the wait in effect; after a tool call of the session's own
      it shows the wait over with reason `activity`. The need reads blocking
      after both. (R10, R11, R19)
- [ ] A host program ends its wait on a need, or records one that doesn't name
      it: the need stays blocking. The session's own wait without it makes it
      non-blocking. (R11)
- [ ] A `next-instruction` wait reads as that value with `met: unknown`, armed
      with reason `owner`. After it, the owner's `decisions open --person` list,
      the run's person count, and the session's decisions are unchanged, and a
      `koto next` on the session reports no gate held by it. (R13)

Template marker

- [ ] A throwaway template state marked as waiting on the session it dispatched:
      after `koto next` enters it, the read shows the wait with that state as its
      source, and the agent ran no other command. (R14, R15)
- [ ] A marked state whose `checks` target comes from a template variable
      records the variable's value as the target. (R14)
- [ ] In a marked state, a context write ends the wait with reason `activity`;
      the next `koto next` that stays in the state records it again. An agent
      declaration made in the state survives the next tick. Transitioning out
      ends the wait with reason `transition`. (R15, R16, R19)
- [ ] A marker with an unknown kind, one with an unknown signal, and one missing
      a required target each fail to compile with an error naming the state.
      (R17)
- [ ] Every template under `plugins/` and the test fixtures compiles to
      byte-identical output and the same hash as on the main branch before this
      feature. (R18)

Over

- [ ] With the plugin hook installed, a session declares a wait through the CLI
      in a Bash tool call; the next read shows it still in effect. A following
      non-koto Bash tool call makes the next read show it over with reason
      `activity`. (R19)
- [ ] After a wait is declared, `koto context add` by the session makes the next
      read show it over with reason `activity`; running the read itself, or
      `koto status`, does not. (R19)
- [ ] Two reads with no hook invocation and no koto write by the session between
      them return the same wait, unchanged. (R20)
- [ ] A waiting session that reaches a terminal state reads its wait as over
      with reason `session-ended`. (R21)

The read

- [ ] The read of an unknown session name exits non-zero naming it. (R24)
- [ ] The read by harness session id returns the same wait as the read by the
      koto session name it resolves to, including when the wait was recorded on
      an earlier anchor of that harness session than the current one. A harness
      session id with anchors and no wait reads `none-declared`; an id with no
      anchor exits non-zero naming it. (R25)
- [ ] The read's JSON carries a version field. (R26)
- [ ] A wait declared in a harness session where the hook left no stamp reads
      `activity_hook: unseen`; the same declaration made through a shell call
      the hook saw reads `activity_hook: seen`. (R32)
- [ ] A benchmark test reads a session with 10,000 events, with networking
      disabled, and its median over five runs is under 1 second. (R27)
- [ ] A test linking only the shared reader crate, given the same current time,
      computes a read equal to the command's JSON. (R28)
- [ ] A session created by the previous koto release reads as no wait in effect;
      the schema version in a log holding wait records equals the current one;
      the previous koto release reads that log without error. (R29)
- [ ] A test counts file-system calls the hook makes on a tool call with no wait
      in effect, before and after this feature; the difference is at most one.
      (R30)
- [ ] The three koto skills cover declaring, clearing, reading, the marker, and
      declaring last; their evals pass. (R31)

## Out of Scope

- **Noticing unarmed stops across the fleet, and pushing those sessions.** This
  feature writes the record; a check that reads it and acts is separate work.
- **Waking a session when its wait is met.** koto rings its wake signal where
  R8 says; turning a ring, a passed time, a finished CI run or an outside event
  into a turn for the harness session is a wake path built on this record.
- **Checking CI or outside events for the session.** koto records `checks` and
  `event` items and their named signal; it doesn't poll a CI provider.
- **Expiring stale waits.** A wait stays in effect until R22 ends it; nothing
  times it out.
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
  back to work without touching koto keeps reading as waiting. R32 makes that
  case visible as `activity_hook: unseen`. What stays hidden is a hook that is
  installed and fired when the wait was recorded, then starts failing
  mid-session: the wait reads `seen` and keeps reading as waiting. koto can't
  detect that cheaply, and nothing expires it.
- A session that declares its wait and then makes another non-koto tool call
  before its turn ends has ended that wait by R19, and reads as unarmed.
  Declaring must be the last act of the turn (R31).
- A session that found other work while its question is open has to say so, by
  clearing its wait or declaring one without the need. Until then the need
  reads blocking although the session works.
- Leaving a marked state takes back what its marker named, although the need may
  still be open. A session that goes on being held up by it declares a wait.
- A subagent can still end or replace the wait of the session that started it by
  running `koto wait set` or `koto wait clear` on that session's name, or by
  writing to its log.
- Armed means at least one unmet item has a signal. A session woken by one item
  while another is still unmet has to declare again before it stops.
- `next-instruction` ends by R19 like any other wait: koto doesn't tell the
  owner's message apart from another program's wake, only whether the session
  then acted.

## Decisions and Trade-offs

**Blocking is read from the waits, not stored on the need.** A stored mark on
each need would be a second record of the same fact, written by a different
command, and the two could disagree after a crash between the writes. Reading
it from the recorded waits keeps one source and makes the move between blocking
and non-blocking a side effect of declaring a wait, which the session does
anyway when it stops. The cost is that a reader of a need has to read the
raiser's waits too; R12 puts both in one read.

**A wait's end leaves its needs blocking.** At first a need was blocking only
while the wait in effect named it
([koto#1451](https://github.com/tsukumogami/koto/issues/1451)). But a wait ends
at the next tool call, whoever makes it, and the question is as open after that
call as before. A reader then took a session held up by its question for one
that isn't. So only the session itself takes the mark back. The cost is a need
that reads blocking for too long when a session moves on without saying so.
That errs to the side of a question the owner looks at too early.

**koto doesn't check pull request or CI waits as met.** The alternatives were
koto polling the CI provider on reads, or a koto-side watcher. Either puts a
network call and provider credentials into koto's read path, which R27 rules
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
