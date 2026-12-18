---
schema: brief/v1
status: Accepted
problem: |
  Changing a session's working directory is treated as moving the session:
  `koto session rebind` refuses writes from the old directory, can move older
  sessions in the bucket, and a second host can't find the run from the new
  directory. A recorded environment can't be refreshed (koto#971).
outcome: |
  A session's working directory is an ordinary setting. Changing it leaves the
  session's id, name and stored location alone, refuses no write, and a second
  host opens the run by name afterwards. The recorded command environment can
  be refreshed deliberately.
---

# BRIEF: A session's working directory is a setting

## Status

Accepted

This brief frames the problem for `docs/designs/DESIGN-session-working-directory.md`.
It restates koto#698, koto#536, koto#702 and koto#971 and adds no requirement of
its own.

## Problem Statement

A checkout moves, or a worktree is deleted and the run carries on in another
one. Today that is a `koto session rebind`, which records an epoch and retires
the old directory, so a command from the old directory is refused, and so is
the rebind that moves the session back. For a session from before koto recorded
its bucket prefix, the move also changes where the session lives in the
bucket. A live child isn't moved with its parent (koto#698). A host that has no
copy of the session and runs from the new directory is told the session can't be
located.

## User Outcome

Whoever moves a run to another directory, a person or a script, keeps the same
session: same id, same name, same stored location. Nothing is refused, whether
the move is to another worktree and back or after the first directory was
deleted. A reviewer on a second host opens the run by name and reads the same
log.

## User Journeys

### Move a run to another worktree and back

A running child is moved to another worktree and then returned. The outcome is
the same session id, no refused write, and one copy of the run in the bucket.

### Continue after the first directory is deleted

The directory a run started in is removed and the run is pointed at a new one.
The outcome is that it continues from the state it was in.

### Open the run from a second host

A reviewer on another host opens the run by name after the move. The outcome is
the same log.

## Scope Boundary

In scope: the command that changes a session's directory, the records it leaves,
where the session is found afterwards, and refreshing the recorded command
environment.

Out of scope: handing a run to a different driver (replace), looking a name up
across the whole bucket, and the layout of a parent's list of children.

## References

- koto#698, #536, #702, #971.
- `docs/designs/DESIGN-session-working-directory.md`, the design that answers it.
