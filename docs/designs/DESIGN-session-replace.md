---
schema: design/v1
status: Draft
problem: |
  koto has no way to continue a session in a new one that holds everything
  the old one held. `koto session import` copies a whole session under a new
  id but runs only on the cloud backend, drops the decisions an earlier
  import carried, and commits with an unconditional marker write.
  `koto init --supersede` fences the old session first and copies only
  chosen keys afterwards, so a failed copy strands both runs (koto#560), and
  its fence is checked against each host's local copy. Neither leaves a
  successor that can outlive its predecessor, so old sessions have to be
  kept and walked back to. `koto session replace` needs to copy a session
  that stands alone into a new session with its own id, seal the old one
  with one conditional write that every writing command on every host
  honours, and do it the same way on one host and between two.
---

# DESIGN: Session replace

## Status

Draft

## Context and Problem Statement

A koto session is a name, an id, an event log, its context keys, its
decision records and a compiled template. People and scripts keep going
back to an old session for three reasons: a successor holds only part of
what its predecessor held, a successor's decisions are read by walking back
through predecessors, and the old session has no reliable way to refuse a
late writer. This design gives koto one operation that fixes all three for a
session that stands alone: `koto session replace`.

Evidence labels used throughout: **reproduced** means run against koto in a
throwaway `KOTO_HOME`, with the local backend or a fake bucket; **read** means
seen in code at commit `a94983af` or in an issue; **inferred** means concluded
from those.

### What exists today

`koto session import` is the only path that copies a whole session under a
new id (read: `CloudBackend::import_session`, `src/session/cloud.rs:8738`).
It copies the event log byte for byte and appends a `session_imported`
event, copies every context key the manifest lists with a size and SHA-256
check, carries pins, decision records and question packets as their own
objects, and writes `koto/imported-from` plus a `continues` relation. Its
order is copy first, then mark the source with `migrated.json`. Four things
keep it from being the answer:

- It runs only on the cloud backend (read: `import_requires_cloud`,
  `src/cli/session.rs:2025`).
- Its commit, the migrated marker, is an unconditional PUT after a GET
  re-check; the code's own comment says the re-read "narrows that window but
  doesn't close it" (read: `cloud.rs:9889-9953`).
- A decision body is carried only when it names the source's own session
  id, so importing an imported session drops what the first import carried
  (read: `cloud.rs:9755-9811`).
- Nothing reads the pushed copy back before the marker is written (read).

`koto init --continues OLD --supersede` writes a `session_superseded` fence
into the old session's log with `If-Match` on the ETag it pulled, then a
create-only `koto/superseded-by` marker, then creates a fresh session from a
template and copies only the `--carry` prefixes (read:
`src/cli/init_supersede.rs:1-61`, `src/session/cloud_supersede.rs:322-414`).
The fence is a real conditional commit, but it comes first, so a carry that
keeps failing leaves the old run fenced and the new one missing keys
(koto#560, open). Writers honour the fence by reading their own local copy,
pulled first on the cloud backend (read: `refuse_if_superseded`,
`src/cli/mod.rs:2001`), and a stale host's state push is refused at the
bucket (read: `superseded_refusal`, `cloud_supersede.rs:744`).

`koto session replace` existed until #1032 removed it on 2026-12-18. It meant
the opposite of this design: it restarted the work in a fresh session that
carried nothing and closed the old one with a fence marked `replaced: true`
(read: `git show a94983af^:src/cli/init_replace.rs`). Readers still treat a
`replaced` fence as "not a predecessor" for decision chains and wake rings
(read: `src/decisions/chain.rs:474-477`, `src/engine/supersede_chain.rs`),
and nothing writes one any more (read: grep finds only tests).

### Facts about the store this design has to work with

- **A session's place is its name.** Under the cloud backend every key is
  `<prefix>/<name>/...`, where the prefix is 16 hex characters of a SHA-256
  of the working directory, or the prefix the header records (read:
  `state_key`, `cloud.rs:2908`; `home_prefix`, `cloud.rs:1524`). The local
  store is flat by name on each host (read: `local.rs:217`). A new session
  that keeps the old name in the same workspace lands on the same keys.
- **A push writes over a log with a different session id at the same key.**
  When the bucket's log names another `session_id`, `state_log::compare`
  returns `Unrelated` (read: `src/session/state_log.rs:54-64`), and
  `put_state_stamped` retries and replaces it under the directory's own
  prefix (read: `cloud.rs:2470-2480`). That is how `init --replace-terminal`
  reuses a finished run's name today.
- **The only conditional write is on single objects.** `put_state_if` sends
  `If-Match` on an ETag or `If-None-Match: *` (read: `cloud.rs:2570`). There
  is no object-store lock or lease; every lock is a host-local `flock` (read:
  `src/session/mod.rs:1146`).
- **Context objects go up before the conditional state PUT.** A flush and a
  settle PUT each `ctx/<key>` and `ctx/manifest.json` unconditionally, then
  the state log with `If-Match` (read: `cloud.rs:5515-5662`, `:5366-5440`).
  A tick trusts its first listing for the whole tick (read: `tick_fresh`,
  `cloud.rs:2188`).
- **Not every write appends an event.** `koto context add` logs a
  `context_added` event with the value's SHA-256, so the log's ETag moves
  (read: `cloud.rs:5097-5168`). A plain `koto decisions record`, an answer or
  a pass-up writes only a create-only decision object (read:
  `src/decisions/store.rs:1-21`), so the log's ETag doesn't move.
- **A successful `koto next` makes exactly nine requests**, pinned by tests
  that say later changes may lower the count, never raise it (read:
  `tests/store_mismatch_test.rs:569-584`, `tests/version_record_test.rs:477`).
  The flush's migration check is a listing whose prefix is the marker's own
  key (read: `read_migration_marker_of`, `cloud.rs:859`; `object_listed`,
  `cloud.rs:2816`).
- **Older builds tolerate new fields.** `EventPayload` is untagged, unknown
  event types land in `Unknown`, and untagged struct variants ignore fields
  they don't know (read: `koto-session-reader/src/engine/types.rs:1621`,
  `:2075-2092`, `:2298`).
- **No version floor exists.** The version record holds `{version,
  last_sync_base, machine_id}` and nothing else, and koto#669 is open with no
  linked change (read: `src/session/version.rs:24-32`).
- **Pulls aren't atomic.** `force_pull_session` writes each context file
  with a plain `fs::write` after replacing the log, and never checks the
  fetched bytes against the manifest's hashes; `write_local_state_bytes` is a
  plain `fs::write` too (read: `cloud.rs:6257-6362`, `:6048`). A local
  context write truncates the file before writing it, which is where an
  interrupted write leaves a short key (koto#375; read: `local.rs:1060`).
- **Decisions and answers are bound to the session id, not the name.** Each
  decision body records the holder's name and id, and an owner's Ed25519
  attestation signs `<raiser session id>/<decision id>` (read:
  `src/decisions/attest.rs:105`). Answers sit in the answerer's session under
  `koto/aimed/<raiser id>/` (read: `src/decisions/questions.rs:6-11`).
- **`decisions raised` walks back.** It reads the session plus
  `run_predecessors`, which needs a `continues` link and a confirmed
  supersede marker (read: `src/decisions/questions.rs:815`,
  `src/decisions/chain.rs:498`). `koto session chain` walks the local store
  only, up to 64 hops (read: `handle_chain`, `src/cli/session.rs:1208`).
- **A fenced session reads alive forever** for retention, since it never
  reaches a terminal state (koto#583).

### The gap

Replace has to copy everything first and seal second, with the seal a single
conditional write that fails if the old session moved on, honoured by every
writing command on every host at no cost to a successful tick. The copy has
to be checked whole before the seal, survive a kill at any point, and give
the same result whether the bytes travel inside one store, between two
workspaces of a bucket, or (later) in a file. The new session has to read
its own past, including decisions signed over ids it no longer carries,
without walking back to sessions that may have been removed.

This design covers a session that stands alone: no running child, no parent,
no open request leg, no open question. Replacing a session inside a live
tree, and moving its ties, is a later design; this one refuses those cases
and names what it refuses.

## Decision Drivers

1. **The new session is whole.** It holds every event, key, decision,
   answer and template the old one held, and never reads the old one to
   understand its own past. The old one can then be removed by hand with
   nothing lost.
2. **A new identity every time.** The new session gets a new session id.
   The old ids stay as data, because signed answers name them.
3. **The name moves by default.** Callers rebuild a session's name on each
   use (shirabe's `scope-<topic>`, `execute-<slug>`, an issue's run) and
   expect it to reach the live session, so the successor takes the old name
   unless the caller picks a new one, which it does when the old driver may
   still be running. That holds inside one workspace and on the local
   backend, not only across workspaces.
4. **One commit point.** A single conditional write seals the old session.
   Before it, the old session is untouched and usable; after it, running the
   same command again finishes the job.
5. **Every writer is refused.** Any writing command, on any host that can
   reach the store, is refused at a sealed session and told the successor,
   at no extra request on a successful tick.
6. **One package, any route.** What a package holds and how it's checked
   don't depend on how it travels: inside one store, across a bucket, or as
   a file later.
7. **Same command, same result** on one host and between two.
8. **Refuse rather than lose.** A session with live ties is refused, with
   each tie named.
9. **Cost follows what moves.** A copy that moves nothing shouldn't take
   thousands of requests (koto#745 reports 28 minutes for one 3 MB session).
10. **Older binaries exist.** No backward compatibility is owed, but an older
   koto on some host's path may still write. A released version floor
   (koto#669) is a precondition, not something this design builds.
11. **Coexistence.** `session import` and `init --supersede` stay until a
    later removal; while they exist, each refuses a session the others have
    half done, and replace refuses theirs (the hazard koto#818 named).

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
