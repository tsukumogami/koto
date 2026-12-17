---
schema: design/v1
status: Draft
problem: |
  koto has no record of what a stopped session waits for. Adding one means a
  new kind of fact on a session's log that three paths write (an agent's
  command, the engine on entering a template state, and a turn-level hook that
  sees the session go back to work), that a pure read can turn into "armed or
  not, which needs block", and that programs outside koto can find by harness
  session id within a few seconds.
upstream: docs/prds/PRD-declared-waits.md
---

# DESIGN: Declared waits

## Status

Draft

## Context and Problem Statement

A session's wait is a fact koto doesn't hold today. Today's koto has pieces
that look like waits, but none of them is a record. Gate-blocked status is
derived at read time from the last gate result. The "temporal" blocking
category marks `children-complete`, `request-leg`, pending polls and running
background actions as waits in a `koto next` response, and stores nothing. The
per-session wake file under `~/.koto/wakes/` carries content-free "look again"
lines, rung by a request leg's result, an answer to a decision, and an
escalation to a session. No subscriber is recorded and no wait is named.

The PRD asks for four things that koto has to build.

**A record three writers share.** An agent declares or clears its own wait
with one command (R1-R3). The engine records a template state's wait when the
session enters the state and on every tick that leaves it there, and ends it
when the session leaves (R14-R16). And something has to notice the session
going back to work, which koto can't see directly because it has no notion of
a turn. The PRD settles that the first koto write by the session, or the first
non-koto tool call the koto plugin's hook observes, ends the wait (R19). A
turn that does neither, such as a keep-alive wake, leaves it alone (R20).

**A read that is a pure function of stored facts.** Each item has a met state
(`true`, `false`, `unknown`) that koto computes for `session`, `need` and
`time` items from its own records and clock (R5). From the items and their
signals the read derives `armed` and one reason from a closed set (R9). From
the wait and the session's raised typed needs it derives which needs are
blocking (R10-R12). The same computation has to run inside the shared reader
crate, `koto-session-reader`, which other programs link (R28). That crate is
read-only by lint, so the derivation can't depend on anything it can't read.

**Lookup by harness session id.** niwa and bunki know a session by the id the
harness gave it, not by a koto session name. The read must accept that id and
find the wait most recently recorded by that harness session, across every
anchor koto opened for it (R25). It must return in under a second, touching
only the local store (R27). niwa's answer commands get 5 to 20 seconds; bunki
gives each koto call 3 seconds.

**A signal for `session` waits.** A `session` item is armed by koto itself:
when a named session reaches a terminal state, koto rings the waiting session's
wake file (R8). Today only the request-store dispatch path rings. A child's
terminal tick appends `ChildCompleted` to its parent's log without ringing, and
a session named in an ad-hoc wait has no link back to whoever waits on it.

The affected code:

- the event payload enum in `koto-session-reader/src/engine/types.rs`
- the advance loop in `src/engine/advance.rs`, where `clear_on_entry` already
  runs a per-entry write
- the template source and compiled types (`src/template/compile.rs`,
  `koto-session-reader/src/template/types.rs`)
- the decisions reader that resolves typed needs (`resolve`, `is_open`,
  `decisions raised`)
- the wake signal (`src/engine/wake_signal.rs`)
- the koto-skills plugin's PreToolUse(Bash) hook
  (`plugins/koto-skills/hooks/pre-tool-use-agent.sh`)

## Decision Drivers

- **One source of truth per fact.** Blocking is read from the wait, not stored
  on the need (PRD decision). The same principle applies to "over": whatever
  ends a wait must be derivable from the log, not kept in a second store that
  can disagree with it.
- **The reader crate computes the read.** Every input to the read has to be in
  the session store or passed in (the current time), so `koto-session-reader`
  gives the same answer as the command (R28).
- **Additive storage.** Sessions created before this feature, and logs read by
  the previous koto release, keep working: new event variants are additive,
  unknown events degrade to `Unknown`, and the schema version stays put (R29).
  Templates without the marker compile byte-for-byte as before (R18).
- **The hook is nearly free when nothing is waiting.** The PreToolUse(Bash)
  hook runs on every Bash call in every session that has the plugin. With no
  wait in effect it may add at most one file-system call (R30). Most of the
  time nothing is waiting, so the common path must not start koto.
- **Fast lookup by harness session.** The read by harness id must not scan the
  session store (R25, R27).
- **No network in the read.** koto doesn't query CI providers or the harness
  (R5).
- **Reuse existing patterns.** `clear_on_entry` for per-entry engine writes;
  `koto/links/held-by` for links between sessions; the wake file's `ring` for
  signals; the hook's existing classifier for "is this Bash call koto?".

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
