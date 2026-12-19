---
schema: design/v1
status: Draft
problem: |
  Several hosts write one shared cloud bucket, and nothing in the bucket says
  which koto releases may write it. An older build keeps writing in the
  layout it knows, so the name index can't be declared complete until an
  operator checks every host's version by hand, and session replace
  (DESIGN-session-replace.md) can't seal anything until builds too old to
  honour a seal are refused before their first write. koto#669 asks for a
  minimum version recorded in the bucket, a refusal that names it, and a
  floor that only moves when someone raises it on purpose.
---

# DESIGN: Bucket version floor

## Status

Draft

## Context and Problem Statement

A cloud bucket is shared by every host that points at it, and each host
runs whatever koto is on its path. Nothing in the bucket records which
releases are safe to write it. koto#669 names the first place this hurts:
the name index (`koto-names/`, DESIGN-cloud-missing-session-lookup.md) can
only be declared complete once every writer maintains it, and the only way
to know that today is to ask each host. One forgotten host quietly breaks
the guarantee.

Session replace (DESIGN-session-replace.md, koto#1043) makes this a hard
precondition. A replace seals the old session with a fence that only builds
from v0.31.0 on read correctly at a recorded prefix, and the replace design
ships its readers in a release of their own before any build writes a seal
(its Decision 6). It needs four things from the floor:

1. Builds older than the floor are refused before their first write,
   including the unconditional context PUTs and the create-only decision
   PUTs.
2. The refusal rides a read the write already makes, so a tick costs
   nothing extra.
3. The floor is released and in effect in the store before replace seals
   anything there.
4. Replace reads the floor once per run and refuses `replace_floor_unmet`
   when it's missing or too low.

The parent-child list design (DESIGN-parent-child-list.md, koto#1034) waits
on the same floor before it can drop its reader for the legacy
`ChildCompleted` event.

What the code does today:

- **No floor exists.** The per-session `version.json` is a sync counter
  (`{version, last_sync_base, machine_id}`), not a release
  (`src/session/version.rs:24`). koto knows its own release through
  `env!("KOTO_VERSION")` (`src/buildinfo.rs:12`), and nothing compares
  releases.
- **No bucket-wide object is read on a write.** Every read a tick makes is
  scoped to the session: the probe lists `<prefix>/<id>/`
  (`src/session/cloud.rs:1975`), and `open_batch` adds the migration and
  version listings (`cloud.rs:5207`). The name-index declaration
  `koto-names/_complete` is read only by a lookup that missed, or after a
  refused index-entry PUT (`cloud.rs:1324`, `:2343`), and the module says a
  write path never reads its memo (`src/session/name_index.rs:284`).
- **The tick's requests are pinned.** `koto next` after `init` makes nine
  requests, and the test says later changes may lower that count but never
  raise it (`tests/store_mismatch_test.rs:571-584`).
- **Writes have no single choke point.** `put_object` (`cloud.rs:4646`)
  checks the read-only and offline flags, but the state PUTs, the summary,
  the index entry, pin and release records, conditional decision and aimed
  pointer PUTs, and the manifest and context writes in `sync.rs` call the
  bucket directly.
- **Every verb is already classified.** The store guard's pre-check
  (`src/cli/store_guard.rs:36`) sorts each verb into read-only, unguarded
  or writing in a match with no catch-all arm, so a new verb doesn't
  compile until someone classifies it.
- **There's a host-side memo to copy.** A lookup remembers what it last read
  of the declaration in `cloud-index.json` under the koto home, keyed by
  endpoint and bucket, and skips the read while the memo is young
  (`name_index.rs:287`, `cloud.rs:1351`).
- **There's an operator command to copy.** `koto session index declare`
  prints what it will write, asks `[y/N]` unless given `--yes`, and PUTs the
  declaration (`src/cli/session_index.rs`).

A floor can only refuse a build that reads it. Every release before the one
that ships this check will keep writing whatever the floor says, so the
check is only as strong as the hosts that have upgraded to it. That limit is
the reason the floor has to exist early: the replace design needs every
host that matters to be on a floor-aware build before it seals anything.

## Decision Drivers

- **Refuse before the first write.** A build below the floor changes nothing
  in the bucket: no context PUT, no decision PUT, no index entry, no state.
- **No cost on a tick.** The pinned nine-request `koto next` stays at nine.
  A floor read may cost a request, but not on every command.
- **Explicit raise.** The floor moves only when an operator runs a command
  that says so. No client raises it as a side effect of writing.
- **A refusal says what to do.** It names the running version, the floor and
  how to upgrade, in one JSON object with a stable error code.
- **Reads stay open.** A build below the floor can still read sessions,
  status and decisions; only writes are refused.
- **Bounded staleness, stated.** A host may act on a floor it read a while
  ago. How long is a fixed number, so replace can wait it out and say it
  did.
- **The local backend is untouched.** A floor is a cloud bucket concept; the
  local store makes no request today and keeps making none.
- **No migration machinery yet.** No layout change is waiting on a format
  number, so the design doesn't build one; it leaves room for one.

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
