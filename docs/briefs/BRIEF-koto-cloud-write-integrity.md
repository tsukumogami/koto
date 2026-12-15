---
schema: brief/v1
status: Accepted
problem: |
  On the cloud backend a koto write can miss the bucket and still exit 0. With
  the bucket unreachable, koto keeps the write on this host and only warns on
  stderr; with the cloud settings missing, it writes to the session's local
  copy and says nothing. Callers read stdout and the exit code and see neither.
outcome: |
  A caller can trust exit 0 from a writing command: the write is in the store
  the session belongs to. When it isn't, the command exits non-zero with a
  stable code on stdout that says what was kept on this host and how to push
  it, and a write aimed at the wrong store is refused before it lands.
motivating_context: |
  Agents drive koto in loops and act on its exit codes, and a run's record is
  how another host resumes a session or a coordinator reads what a worker did.
  koto#671 and koto#672 reported the two shapes; an exploration on 2026-12-14
  reproduced both on v0.50.0 and found they come from one policy, not two bugs.
---

# BRIEF: Cloud write integrity

## Status

Accepted

This brief frames the problem behind koto#671 and koto#672 and the related
reports listed under References. It follows an exploration that read every
write path of the cloud backend at v0.50.0 and reproduced the main failures by
hand.

## Problem Statement

With `session.backend` set to `cloud`, koto treats the store under its own root
as the truth and the bucket as a copy that catches up. Each default write goes
to this host first. If the push that follows fails, koto prints a line starting
`warning: cloud sync` on stderr, leaves stdout as it would have been, and exits
0. That was a deliberate choice, made when the reader was a person at a
terminal.

The reader is now usually a script or an agent. shirabe's scripts and niwa's
hooks check the exit code and throw stderr away, so a run can go from
`koto init` to its last `koto next` with the bucket holding none of it, and
nothing the caller observes differs from a run that synced. Run against an
endpoint that refuses connections, koto 0.50.0 does this:

- `koto init` exits 0 with six warnings; the bucket has no session.
- `koto next --with-data` exits 0 and prints the next directive; nothing is
  pushed.
- `koto session flush`, the command meant to force a push, prints
  `{"flushed":false,...}` and exits 0.
- `koto context add` exits 3 with a JSON error. It was made strict earlier, so
  the commands disagree with each other.

Repair depends on the same host running another koto command on the same
session. The records of what is owed live under koto's root on that host. A
worker in a short-lived checkout that exits after a failed push leaves the
bucket short for good.

A second shape needs no outage. The local store and the cloud backend's local
copy are the same directory, and the backend is chosen once per process from
configuration, never from the session. A process that lacks the cloud settings
(a hook run with a trimmed environment, a child launched with them stripped, a
project file that resets the backend) resolves the local backend, finds the
session, and appends. There is no warning and the exit is 0. A cloud session
driven to its last state this way was then cleaned up locally: the end of that
run existed nowhere. The session's header already records the bucket and prefix
it belongs to, and only `koto init` reads that record.

Reads feed the same problem. A check for whether a session exists reads any
failed request as "absent", so `koto init` during an outage creates a session
whose name the bucket may already hold.

## User Outcome

Exit 0 from a writing command means the write is in the store the session
belongs to. A caller doesn't need to read stderr or run a second command to
know.

When the bucket can't take a write, the command says so on the channel callers
already read: a non-zero exit in the class koto uses for infrastructure
failures, and a JSON object on stdout with a stable `code`. The object says
whether the session's state moved on this host, so the caller knows not to
submit the same evidence again, and names the command that pushes what is
owed. That command fails too while the bucket is down.

A write to a session that belongs to a bucket, made by a process that resolved
another store, is refused before anything is appended. Someone who means to
work on a cloud session without the bucket says so on the command, and the
session's record shows that they did.

A session that doesn't exist and a bucket that couldn't be asked read
differently everywhere, not only in the lookups that already tell them apart.

## User Journeys

**An agent ticking a workflow during a bucket outage.** A skill's loop runs
`koto next` with evidence. The bucket returns errors. Today the loop gets a
directive and carries on, and another host that later attaches sees an old
state. With this feature the command exits non-zero, the JSON says the state
advanced here and the push is owed, and the skill stops with that reason. When
the bucket is back, `koto session flush` pushes the owed writes and the loop
resumes from the directive `koto next` returns.

**A hook that runs with a trimmed environment.** A workspace hook closes a
session's anchor when its checkout is reclaimed. The hook's environment carries
no cloud settings, so koto resolves the local store. Today the close lands in
the local copy and reports success while the bucket's copy stays open. With
this feature the write is refused with a code naming the mismatch, the hook's
owner sees a failure, and the fix is to pass the backend settings to the hook.

**A coordinator reading what a worker did.** A coordinator on another host
reads a worker's session from the bucket. Today a worker whose pushes failed
looks idle or half done. With this feature the worker's run stopped at the
first write that didn't reach the bucket, so what the bucket shows is what the
worker completed.

**A person working offline on purpose.** A developer on a train wants to keep
ticking a cloud session. They pass the offline option on the command. koto
writes locally, says in its output that the write is local and owed, and the
next command with the bucket reachable pushes it.

**An agent starting a session while the bucket is down.** A skill runs
`koto init` for a name. Today the existence check reads the outage as "no such
session" and creates one. With this feature the command reports that it
couldn't check, using the reply koto's lookups already give, and creates
nothing.

## Scope Boundary

IN:

- Every default writing command on the cloud backend: starting a session,
  ticking it, rewinding and cancelling it, adding and removing context,
  cleaning a session up (including the cleanup a last tick performs), and the
  command that forces a push.
- A check, on every write, of the store a process resolved against the store
  the session's own record names, with an explicit and recorded way to
  override it.
- The ways a process ends up on the wrong store without asking for it: missing
  settings, a project file that resets the backend, cloud selected with no
  bucket or endpoint.
- The session's version record: a failed write of it, and the unguarded update
  that lets one host conflict with itself.
- Existence checks that read "couldn't ask" as "absent" where they lead to a
  write.
- Removal order: a session's local copy removed before the bucket's copy is
  confirmed gone, and the prune that deletes a copy an import moved.
- A pull onto a host that has no directory for the session yet.
- A stable code for each new refusal, documented with the other error codes.
- The callers that would otherwise start failing or stay blind: the two
  workspace hooks that run koto without backend settings, shirabe's launch
  policy and test guard that strip those settings, and the two shirabe sites
  that decide by matching koto's message text.

OUT:

- The name index's operator experience (hints, entry caps, a read-only report).
  Those are reads and have their own issues.
- Sessions that land under another directory's prefix after a rebind or an
  import. That is a different cause, tracked separately, though a refusal here
  may make some of those cases louder.
- The request cost of a cloud tick or a context read. The stricter rule must
  not add requests to a tick that succeeds; reducing today's count is other
  work.
- A minimum koto version recorded in the bucket.
- The local backend's own behaviour for sessions that never belonged to a
  bucket. Nothing changes for them.
- Making a local write and a bucket write atomic with each other. The feature
  reports a gap; it does not remove the possibility of one.

## References

- koto#671, koto#672, koto#691, koto#657, koto#667, koto#647, koto#473,
  koto#370, koto#378: the reports this brief gathers.
- `docs/designs/current/DESIGN-cloud-missing-session-lookup.md`: the shipped
  rule that a check which can't finish is never answered as not-found.
- `docs/designs/current/DESIGN-koto-cloud-session-config.md` and
  `docs/designs/current/DESIGN-config-and-cloud-sync.md`: where bucket failures
  were made non-fatal.
