---
schema: design/v1
status: Current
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
decision: |
  `koto session replace N` checks that N stands alone, writes an attempt
  record beside it, and copies its whole past (log, keys, decisions, answers
  aimed at it, template) into a successor with a new id. By default the
  successor keeps the name N and lives at a bucket prefix hashed from its own
  id and recorded in its header; on the local backend it's swapped into N's
  directory. The copy is checked against a package index in the receiving
  store, and the successor's header carries a cumulative list of every id it
  absorbed, so signed answers stay valid without walking back. The commit is
  one If-Match PUT that appends a `replaced` fence to N's log at the version
  the package was cut from; a packs marker, a late-record carry, a forward on
  the name's first log and a release follow, and running the command again
  on any host finishes them. Writers meet the seal through reads they
  already make, and the sealed source keeps a small tombstone with an
  ordinary retention clock.
rationale: |
  Stale hosts PUT context objects without a condition and write over a log
  with another session id under their own prefix, so a successor that shares
  the source's keys can be overwritten; a place hashed from the successor's
  id keeps every stale or older writer in the dead source while the name
  still resolves. Reusing the existing supersede fence as the seal means
  every build since v0.28 already honours it, and the pinned nine-request
  tick is unchanged. A random id per run with resume on the same machine and
  cut, and the seal's If-Match as the only arbiter, avoids leases and clocks
  so one host and two behave the same. In-place commits, move-aside,
  segment-named places, derived ids and exclusive intents were each rejected
  because a stale writer, an older build or a second host could lose data
  under them. The version floor (koto#669) is a precondition, and import's
  conditional commit is a follow-up.
upstream: docs/briefs/BRIEF-session-replace.md
---

# DESIGN: Session replace

## Status

Current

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

### Decision 1: Where the successor lives, how the name moves, and what the seal is

A stale host works out a session's keys from its own mirror. Before its one
conditional state PUT, it PUTs context objects and the manifest without any
condition (read: `cloud.rs:5600-5636`, `:5396`, `:5411`). When that state
PUT meets a log with another session id under the host's own prefix, it
writes over it (read: `cloud.rs:2470-2482`). So a successor that shares keys
with its source can be overwritten by any host, current build or older,
that still holds the source. Driver 3 still wants the name to reach the
successor in the same workspace and on the local backend. The successor
therefore needs a different bucket place that answers to the same name.

The code already has one. `home_of_header` honours a 16-hex
`origin.store.prefix` recorded in the header, at no request cost, and every
key helper builds from it (read: `cloud.rs:1649-1663`, `:241-246`,
`:2908-2915`; shipped in v0.31.0, #508). Fences name their successor by name
and id but not by place (read:
`koto-session-reader/src/engine/persistence.rs:54-66`). The local store and
every local lock are keyed by name, and after a lock wait a writer checks
only the lock file's inode, never the session id (read: `local.rs:968-1000`,
`src/engine/jsonl_append.rs:431-455`).

Key assumptions:

- The version floor (koto#669) ships before replace. With this placement it
  only has to stop builds older than v0.31.0. Those builds ignore a recorded
  prefix, so on a host whose mirror was swapped to the successor they would
  write over the root tombstone (inferred).
- The provider's LIST and GET are strongly consistent after a write, as on
  AWS S3.
- Every append refuses a header whose `schema_version` it doesn't know at
  line one (read: `persistence.rs:310`, `:398-409`; not reproduced), so a
  `u32::MAX` sentinel keeps every build off a successor that isn't released
  yet.

#### Chosen: The successor at a recorded synthetic prefix under the same name; the seal is the existing fence, written conditionally

**Place.** By default the successor keeps name N and lives at `<P'>/N/`.
P' is the first 16 hex characters of a SHA-256 over the successor's session
id. It goes in the header's existing `origin.store.prefix`, so no key format
changes. The header also gains `root`, the name's first place `(P, N)`.

- `--as NEW` puts the successor at `(P, NEW)`, its natural place, with no
  synthetic prefix. A caller uses it when the old driver may still be
  running.
- A replace from another workspace (`--from`) puts the successor at
  `(cwd prefix, N)`, and refuses `replace_name_taken` if a session is already
  there.
- A successor that kept its name is replaced again the same way: its own P'
  is where the next replace reads it from, and the next successor gets a P'
  of its own. Reading that P' as another workspace would send the next
  successor back to `(P, N)`, where the sealed root still is.

Reproduced on the test suite's in-process fake bucket: a steady tick at P'
makes the same requests in the same order as at an own prefix (11 against
11), and the first tick after `init` still makes the pinned nine. A log from
another session placed at P' was refused and left alone, because the
own-prefix overwrite rule doesn't apply there (read: `cloud.rs:1890-1891`,
`:2482`).

**Local backend.** The store is one directory per name, so the name moves by
swapping directories:

1. Stage the successor.
2. Take the source's tick, state and manifest locks without blocking, as the
   same-host import takeover does (read: `cloud_takeover.rs:62-68`,
   `:770-836`).
3. Under those locks, check the log still equals the package's bytes, then
   append the seal.
4. Swap the successor into `<sessions>/N/` with `exchange_dirs` (read:
   `src/engine/atomic_fs.rs:241-308`). The sealed source moves to a
   move-aside name `N_r<k>` (read: `move_aside.rs:17-18`), where it reads as
   a stopped Replaced session.

Every local writer records the header's session id when it first reads it,
and refuses when the header under its lock names another id. The record of
first reads lives in `src/session/id_check.rs`, and the check needs no extra
I/O. Without it, a process waiting on the old lock would append to the
successor (inferred). Under cloud, the replacing host swaps its mirror the
same way but drops the old mirror instead of renaming it. A renamed mirror
would work out `<P>/N_r<k>/` as its home, and cloud move-aside deletes old
remote prefixes (read: `move_aside.rs:24-30`).

**Resolving the name.** The fence gains two additive fields, `place` and
`root`. From the second replace of a name on, the root's sealed log gains a
`name_forwarded` line naming the current place. It's written with
`put_state_if` and If-Match on the root's ETag, never through the append path
or `put_state_stamped`. A stale host's identical re-PUT compares as
RemoteExtends and can't drop the line (reproduced). The forward is only a
shortcut: the fence `place` chain is the source of truth, so a missing
forward costs hops and never misroutes.

Resolution runs in the pull at the start of a command, before a batch opens.
The extra requests each host pays once, then it's back to its steady tick
(inferred from reproduced and read paths):

| Host | After one replace | After k replaces |
|---|---|---|
| Mirror holds the current successor | 0 | 0 |
| No copy, same workspace | +2 (the pull already GETs the root; then a LIST and GET of P') | +2 (the root's last forward) |
| Mirror holds the root, or the last source | +2 | +2 |
| Mirror holds an older successor | n/a | at most +4 (its fence, then the root, then the current place) |
| Local backend | 0 | 0 |

A pending successor is never adopted. The command refuses and says a replace
is in progress. A host in another workspace still gets today's "run it from
that directory" refusal, which now names the place. Only the entry points
where a name has to reach the live session follow the fence: a fleet walk
from a seat (read: the seat walk in `src/decisions/`, at line 692 of its fleet module) and answer delivery, which
already resolves the newest member (read: `src/cli/decisions.rs:2729-2735`).
Status reads, the tie scan and retention read the root as Replaced.

**The bucket name index.** Each replace adds one empty entry,
`koto-names/N/<P'>`, written by `ensure_indexed` before the successor's first
state object (read: `cloud.rs:2412`; reproduced). On a declared bucket, a
refused index PUT fails before the seal. The root's entry stays, because its
prefix still holds the tombstone, and `audit --prune` keeps it (read:
`index_audit.rs:183-190`). No entry body is read or written.

**The order.**

1. Read the package at the source log's ETag E and copy it whole, with
   Decision 2's checks. The successor's log goes first, create-only, with
   `schema_version = u32::MAX` as the pending marker. It takes the place, so
   no part is written over a session that got to `(P, NEW)` before it.
2. The seal.
3. A create-only `<source>/ctx/koto/packs/replaced`.
4. Re-list the source's decision areas and carry any late record verbatim.
5. For a second or later replace of the name, the root forward.
6. Release: one If-Match, header-only PUT that sets `schema_version` back
   to 1.

**The seal.** It's one `put_state_if` on the source's state key. The body is
the exact bytes read at E plus one `session_superseded` line: `by`,
`by_session_id`, `actor`, `at`, `replaced: true`, `place`, `root` and the
package digest. It's sent with If-Match E, and a 501 refuses: the seal never
falls back to an unconditional write. On a 412, replace re-reads the log:
its own fence means the response was lost, any other fence or a migration
marker refuses, and any other change means nothing was committed.

Readers already treat `replaced: true` as "not a predecessor" (read:
`src/decisions/chain.rs:474-477`), and `init --supersede` already refuses
such a source (read: `src/cli/init_supersede.rs:523`). With a kept name,
`by` names N itself. Readers tell source from successor by `by_session_id`
and `place`, and a self-named `by` stops `newest_member` at once instead of
looping (read: `links.rs:803-806`).

**How writers meet the seal inside the budget.**

- Writes that append an event ride the probe they already make. The seal
  moves the log's ETag, the existing pull GETs the new log, and the append
  refuses on the local fence. The pinned nine-request `koto next` is
  unchanged. A seal that lands mid-tick is caught by the flush's conditional
  PUT, which then refuses with `superseded_refusal` (read:
  `cloud_supersede.rs:744-761`). The context objects that writer already
  sent land in the dead source at its own place, never at P' (reproduced).
- Decision verbs are refused before they write, by the packs marker, through
  listings `write_area` already makes. Every build since v0.37.0 reads an
  unexpected object in those areas as unreadable and refuses (read:
  `src/decisions/store.rs:194-222`,
  `koto-session-reader/src/decisions/entry.rs:32-39`).
- A decision write that races replace's re-listing is closed by one fresh
  listing of the session prefix after the create-only PUT, on decision verbs
  only. A writer that sees the seal then waits a bounded time for release and
  checks the successor for its own record. It refuses as "carried" if the
  record is there. If not, it deletes the record from the source and refuses,
  naming the successor.

**Store guard.** Replace goes through the store guard as `Writes(source)`. It
also checks that the target resolves to the store the target will record,
and it refuses `--offline` and `--allow-store-mismatch`. The seal and the
forward bypass `put_state_stamped`, which would overwrite an Unrelated log,
after explicit checks on the bytes replace read.

**The tombstone.** At every sealed place, the root included, the tombstone
is the sealed state log plus `ctx/koto/packs/replaced`. `deletable_keys`
keeps both, the way it already keeps the migration marker (read:
`cloud.rs:418-431`). Prune removes the rest of the session: context objects,
decisions, template and version. An older build's prune doesn't delete a
tombstone either: older retention reads a fenced log as running (koto#583),
and `check_copy_to_delete` refuses a copy with another session id (read:
`cloud.rs:3451-3494`). Deleting the state object would let a stale push
recreate it create-only (read: `cloud.rs:2489-2490`), so the tombstone stays
for good.

This placement is the only one with the name kept where a stale or older
writer either lands in the dead source or is refused. It never reaches the
successor. It changes no key format, and the steady tick costs what it costs
today.

#### Alternatives Considered

- **In place: the successor's log PUT over the source's, If-Match E.** It
  copies nothing. Rejected because a flush in flight across the commit,
  `settle_owed`, and a host with no local version record still PUT context
  objects and the manifest over the live successor (read: `cloud.rs:5396`,
  `:5411`, `:4797-4804`). Older builds overwrite the whole log on Unrelated.
- **Move the source aside, then create the successor at the name.**
  Rejected because a stale host's pushes still reach `(P, N)` and overwrite
  the successor on Unrelated. In the gap after the delete, the create-only
  retry recreates the source with no seal.
- **A recorded segment under the workspace prefix (`<P>/N@<gen>-<sid8>/`).**
  It keeps the successor inside the workspace's listings. Rejected because
  every released build ignores the segment, works out `<P>/N/` and writes
  over the root tombstone (read: `cloud.rs:2470-2482`). Older aimed-index
  readers would also drop answers held at `N@` (read: the fleet module in `src/decisions/`, line 1872), and
  about 45 key sites would change.
- **A forward pointer in the name index (`koto-names/N/_current/<P>`).**
  It keeps the root log write-once and survives the root's removal. Rejected
  because it costs one more request on the commonest catch-up. It also adds a
  second mutable object per name, under a prefix whose writes an undeclared
  bucket may refuse with only a warning (read: `cloud.rs:2314-2385`).
  Surviving the root's removal buys little, since the root tombstone has to
  stay anyway.
- **No forward, only the fence chain and the index walk.** Rejected because
  it costs two requests per hop and stops at the supersede hop cap (read:
  `links.rs:796-814`). It stays as the fallback when a forward is missing.
- **Require `--as` inside one workspace and on the local backend.** That was
  the first evaluation's choice. Rejected under driver 3.

### Decision 2: What a package holds, how it's checked, and where the absorbed ids live

Replace has to keep a successor able to read its own past after the earlier
sessions are removed. Today that breaks twice:

- A decision body records its holder's name and id, so a copy under a new id
  reads it as `unreadable: the body names another session` (reproduced).
- `koto/imported-from` vouches for exactly one earlier id (read:
  `koto-session-reader/src/decisions/entry.rs:204-211`,
  `src/decisions/read.rs:51-63`). A first import reads its carried body as in
  effect, and a copy of that copy loses it again (reproduced, both hops).

The ids can't be rewritten. An owner's attestation signs `<raiser session
id>/<decision id>` (read: `src/decisions/attest.rs:105`, `:546`), and answers
live in their answerers' sessions under `koto/aimed/<raiser id>/`.

Key assumptions:

- Decision 1's seal is conditional on the version the package was cut from,
  and catches decision records written after the cut. It is, and it does.
- The version floor ships first. An older build's header rewrite (rebind,
  move-aside, init) round-trips a header with no catch-all field and would
  drop an unknown `absorbed` field (inferred). The list can be rebuilt from
  `session_absorbed` events, which older builds keep verbatim.
- Holder history is thin until koto#664: each absorbed entry names the holder
  at the cut and the latest driver.

#### Chosen: An absorbed list in the header, the past kept verbatim, other sessions' entries copied into their own area, and a package index checked in the receiving store

**What the package holds.** A package is a versioned index, `package.json`,
plus the bytes it names. These parts are kept exactly as they are:

- The source header, which the receiver reads only to build the new header.
- Every event line, byte for byte, with the count, size and SHA-256 of the
  event bytes, and the cut point (`through_seq`).
- The context keys, listed from a fold of the log (`context_added` minus
  `context_removed` minus `context_cleared`), each with the SHA-256 and size
  of its last add. Today's `keys_the_log_adds` misses `context_cleared`
  (read: `src/session/sync.rs:353-380`), so the fold has to add it.
- A full listing of `koto/decisions/`, `koto/aimed/`, `koto/packs/` and
  `koto/packets/` at the cut, with every body readable or not, and the
  highest decision id.
- Copies of every entry another session recorded aimed at any of the
  source's ids: answers, pass-ups, reversals and lifecycle entries. Under
  cloud they come from one listing per id of the bucket's `koto-aimed/<id>/`
  index (read: `cloud.rs:198-236`); locally, from one index scan.
- The compiled template, whose bytes have to hash to `template_hash`.
- With `--restart`, the source's whole log and its compiled template, as
  archived parts (Decision 4).
- The absorbed list the successor will carry.

Live ties travel only as data and are never applied, because Decision 4
refuses a replace that has any. The receiver works out again everything
local to a host or a place, and drops it:

- Host-local keys and sidecars.
- The `continues` and `closes` links, the anchor keys, and the
  supersede-carry marker.
- The surroundings: execution directory, command environment, origin.

`koto/imported-from` turns into an absorbed entry of kind `imported`.

**The absorbed list.** The successor's header gets a new field, `absorbed`.
It's an ordered, cumulative list, written once when the successor is born.
Each entry holds:

- `name` and `session_id`
- `kind` (`replaced` or `imported`)
- the store
- `from` (the old header's `created_at`)
- `until` (the cut) and `through_seq`
- `held_by` at the cut
- `replaced_by` (who ran it)
- the package digest

The same values go in one `session_absorbed` event at `through_seq + 1`.
Both sit in the one state-log object, so they can't come apart in the store.

**How readers use it.** A session's own ids become its header id plus every
pair in `absorbed`. These readers change:

- `entry.rs`, `read.rs` and `validate_stored`, which repair calls, accept any
  own pair. A header id always beats an absorbed claim, under the rule in
  Security Considerations.
- The question index maps each absorbed id to its holder, so looking up an
  old id needs no full scan.
- `Runs::stands_for` counts absorbed names.
- The retention graph's aimed edges match absorbed ids.

Entries copied from other sessions go to a new area,
`koto/copies/<recorder id>/<record id>`, where the recorder id is the
session id the entry itself names: a recorder that was replaced since has a
new one. An entry koto can't read is copied unchanged under its recorder's
present id and listed as unreadable. When two copies of one entry differ,
the readable one has that name and the other is kept beside it as
`<record id>.<first 12 hex digits of its SHA-256>`. In `koto/aimed/` their ids would
collide with absorbed ids and trip "the id appears in more than one area"
(read: `entry.rs:190-197`).

`decisions raised` reads the session alone. A header-only read replaces
`koto session chain`'s walk. It lists every earlier id in order, needs no
earlier session to exist, and has no hop cap. Signed owner answers stay
valid with nothing rewritten.

**The completeness check.** The receiving store is compared with the index
before the seal. The check never depends on the route:

1. Every part is present with its SHA-256 and size.
   - Locally, the receiver re-hashes what it placed. Each part is written to
     a temp file, fsynced and renamed.
   - In a bucket, each part is hashed before upload. rust-s3 sends
     Content-MD5 on every PUT (read: rust-s3 0.37.1
     `request_trait.rs:745-749`), so a successful PUT means the stored bytes
     match. One listing then confirms every key and size.
2. Nothing in the successor is missing from the index.
3. The successor's log is the new header, the source's lines byte for byte,
   then the `session_absorbed` event.
4. Reading the successor's decisions gives the same identities and statuses
   as reading the source's.
5. The template hash matches.
6. Nothing is owed at the cut.

A source key whose object is missing, or whose hash differs from the log's
last add, refuses the cut and names the key. That's the koto#838 check made
general, and it catches a truncated local key (koto#375) before it can be
copied.

#### Alternatives Considered

- **A cumulative reserved key, `koto/absorbed`.** It's `imported-from` made
  into a list, and it survives an older header rewrite. Rejected because
  context objects go up without a condition and a stale host can overwrite
  them. It would also add one file read per session to every index scan.
- **Events only.** Readers would find each `session_absorbed` event in the
  log. Rejected because every decision read and every index scan would read
  whole logs, which can run to megabytes (koto#891). The event stays, as the
  record the header list is rebuilt from.
- **Re-stamp carried bodies to the new id.** Rejected because attestations
  sign the raiser's id. Answers aimed at the old ids would stop matching, and
  question identity would change.
- **Keep walking back** through `continues` links and `session chain`.
  Rejected because it needs the old sessions to exist, and `session chain`
  reads only the local store and stops at 64 hops.
- **Leave other sessions' answers where they are** and tie their holders
  through retention edges only. Rejected because the successor would then
  depend on other sessions surviving.

### Decision 3: How replace recovers, resumes, races and reports

Decision 1 fixes the order but leaves open how a later run finds an earlier
run's successor. P' is a hash of the successor's id, so a re-run can't work
it out. A pending successor that nobody finishes reads as alive forever.
Replace also has to live alongside `init --supersede` and `session import`,
which commit differently. These code facts shape the answer, all read:

- The cloud probe is a recursive LIST of `<home>/<name>/`
  (`cloud.rs:1988-1993`). `record_probe` looks only at `migrated.json`, the
  state key and the manifest (`cloud.rs:2064-2100`), so a new object under
  `<P>/N/` is seen at no extra request and confuses no reader.
- Prune judges local sessions only (`src/cli/session_prune.rs:49-50`), so a
  successor at P' that no host has mirrored is invisible to it.
- The name-index entry goes up only with the state object
  (`cloud.rs:2296-2302`). Parts copied before the log have no other pointer.
- Import's marker is an unconditional PUT after a LIST and GET
  (`cloud.rs:9896-9955`). Import refuses no fence (`cloud.rs:8401-8434`), and
  supersede checks no `migrated.json`.
- `generate_session_id` falls back to an all-zero buffer when `/dev/urandom`
  can't be read (`koto-session-reader/src/engine/types.rs:4045-4051`), so
  every such successor would get the same P'.
- rust-s3 retries every non-2xx once after a one-second sleep, so a 412
  costs two PUTs and about a second (rust-s3 0.37.1
  `request/blocking.rs:71-83`).

Key assumptions:

- A single-part S3 ETag is the MD5 of the body, so restoring a log's bytes
  would bring its ETag back (inferred). The import undo appends a
  revocation line instead, so nothing depends on this.
- The version floor is in effect before replace ships, so the import and
  supersede changes below reach every build that writes.
- Nothing was reproduced for this decision. Its request counts are read from
  code paths.

#### Chosen: An attempt record beside the source, a random id per run, resume on the same machine and cut, and the seal as the only arbiter

**The attempt record.** The first write of every cloud run is a create-only
`<P>/N/replace/<sid>.json`, sent through `put_state_if` with If-None-Match.
`sid` is the successor's fresh random id, and P' is derived from it. The
record names:

- `sid`, P' and the target name
- an options digest (restart, template hash, `--as`, execution directory)
- the cut: `through_seq` and the SHA-256 of the source's event lines. It
  isn't the ETag, because the local backend has none.
- the machine id, the actor and the start time

Replace refuses to mint an id when `/dev/urandom` can't be read. Locally, the
record is the staging directory `<sessions>/.replace-<N>-<sid>/`, whose name
must never start with `.koto-staging-`, or `sweep_staging` would delete it
(read: `src/session/anchor.rs:72-78`).

**Finding and resuming.** The probe LIST replace already makes returns every
record, so finding earlier runs costs nothing. It's also the only pointer to
a successor no host has mirrored, and prune, cleanup and import all reach it
through the source.

A re-run resumes an attempt only when the machine, the cut and the options
all match. It keeps that `sid`, re-checks P' with Decision 2's checks, and
PUTs only the parts that are missing or wrong. That keeps a re-run after a
dropped connection cheap (koto#745). Any other re-run mints a new `sid`.

**Exclusion and arbitration.** On one host, a flock
`<sessions>/.replace-<N>.lock` is held for the whole run. A second run waits
`--wait`, then refuses `session_busy`. Between hosts nothing else is needed:
every seal is one If-Match PUT on the source log, so exactly one run commits.
A run knows its own seal by the attempt id and package digest the fence
carries.

**Deletion rule.** An unsealed attempt is deleted in only two cases:

1. Its cut's `through_seq` is strictly below the last seq of a source log
   just read unsealed, so its seal can never land.
2. Its own run has released.

It's never deleted on a changed ETag or on age.

For `--as NEW`, the run first writes a create-only claim
`<P>/NEW/replace-target.json`. A claim held by another `sid` refuses
`replace_name_taken`. Only replace reads the claim, so it keeps two replaces
apart and not a session started at NEW. These rules cover those:

- The run refuses `replace_name_taken` when `<P>/NEW/` holds anything but a
  claim.
- That includes what a cleanup leaves behind. A successor beside a migration
  marker would read as moved, and one beside the back-references of a
  session that was continued would read as that session. The refusal says
  which it is.
- The pending log is create-only and goes before any part. Files that turn
  up beside it then belong to a session whose own log hasn't landed, so the
  run deletes its log, and only that, and refuses. When that delete fails,
  the record stays and the same command tries again.
- Once a listing made after the log went up shows no such files, the run
  adds `place_clean` to the attempt record, and only then places a part. A
  re-run of an attempt without it looks again, and a removal of one deletes
  its log and nothing else at the place. A P' made from the attempt's own
  `sid` needs none of this.
- A removal goes parts, log, index entry, claim, record, and stops at the
  first thing it can't read or delete. The record then outlives everything it
  leads to, and the log, which shows the place is the attempt's, outlives the
  parts, so the next replace of N deletes the rest.
- A session can also exist on this host alone, its upload still owed. The
  run reads the id of whatever this host holds at the successor's name
  before the record, again just before the seal, and as its mirror is
  swapped in. The swap may drop only the source, a session the source
  absorbed, or this attempt's own successor. Any other session there refuses
  `replace_name_taken` and is left as it is. After the seal the refusal says
  `sealed: true` and the record stays, so the same command finishes once the
  name is free on this host. A kept name gets the same check.
- The swap puts whatever held the name in the staging directory until its id
  is read, and a run killed there would leave another session's only copy in
  staging. So the run first writes `.swap.json` there: the name, the
  successor's log digest and the ids it may drop. The next replace of N
  reads it before anything else and puts the other session back. When the
  successor has been used since, neither copy moves: the run refuses
  `replace_name_taken` with `sealed: true` and names the directory.
- From just before the swap until the record is deleted, the staging
  directory also holds a copy of the attempt record. A re-run reads it before
  anything else. When this host's copy at the target already has the
  attempt's `sid`, the release and the swap are done, and that copy may have
  been written to since, with uploads still owed. So the re-run never fetches
  the successor again: it deletes the claim and the record and keeps the
  copy. After a kept name, N leads to the successor, so the copy is also the
  only way back to the source's prefix, where the record is. So the staging
  directory goes only once the claim and the record are deleted, and a
  failed delete leaves the next run that way back.
- A re-run may leave out the `--as` the attempt was given. One that names
  another `--as` never finishes the earlier attempt as its own: before or
  after the swap, it refuses `replace_source_sealed` with `next` naming the
  command that finishes it.
- `koto session cleanup` is how a person frees that name, so it deletes the
  bucket's copy only when that is the session this host held as the command
  started. It also leaves a pending successor, and a source sealed for one,
  in the bucket: the re-run finishes from them.

**Crash points (cloud).**

| Killed after | What's left | A re-run | Cleanup and prune |
|---|---|---|---|
| Attempt record | the record; source untouched | resumes if machine, cut and options match | delete it once the source moves past its cut |
| Pending log | the record and a pending log nothing names | keeps the log, or replaces it when the package differs, and under `--as` checks the place for another session's files | as above, P' objects first, then the record |
| Some or all parts at P' | the same, with part of P' | PUTs only missing or wrong parts, then runs the checks and seals | as above |
| Seal sent, response lost | source sealed, successor pending | its own retry gets a 412; the fence carries its attempt id, so it continues | keep the source's bulk while the successor is pending |
| Seal, before release | sealed source, steps 3-6 partly done | any host finishes from the fence's `place` | same |
| Release, records left | finished | sees its own seal: exit 0, `resumed: true`; deletes the records | deletes the records |
| This host's copy swapped, records left | finished; staging holds the record copy | finds the attempt's `sid` at the target on this host and keeps that copy: exit 0, `resumed: true`; deletes the claim and the record | deletes the records |

**Crash points (local).** The run stages into `.replace-<N>-<sid>/`, appends
the fence under the source's locks, then swaps and renames. A crash before
the fence leaves only staging. After the fence, the fence names the `sid`,
so the re-run knows the staging name and finishes the swap or the rename.
Until the successor is at its name, staging holds its only copy. It's
removed only once the session at that name has the attempt's `sid`. The
name is checked again under the source's locks, just before the fence, and
another session there refuses `replace_name_taken` with nothing sealed. One
that takes the name after the fence is left as it is: the run refuses the
same code with `sealed: true`, and a re-run finishes once the name is free.
`exchange_dirs` can't be torn by a process crash. It isn't fsync-durable,
so after a power loss either side can surface, and each maps to a row above.

**Races.**

- **Two replaces on one host:** the flock serialises them.
- **Two replaces on two hosts:** one seal lands. The loser's 412 re-read
  shows another attempt id. If its cut and options match the winner's, it
  exits 0 and names the successor and the winner's machine. Otherwise it
  refuses `replace_source_sealed`. Either way it deletes its own place.
- **Replace against `init --supersede`:** both commit by If-Match on the
  source log, so one wins. Supersede needs two fixes:
  - its cloud loser path has to report `session_replaced` for a replaced
    fence (read: `init_supersede.rs:779-787`)
  - local `fence_locally` needs Decision 1's session-id check under its
    locks
- **Replace against `session import`:** they commit on different objects.
  Replace refuses `replace_source_migrated` (with `"import": "unfinished"`)
  for any of:
  - `migrated.json`
  - a `continued-by` back-reference with no marker and no fence, which
    import writes before it copies (read: `cloud.rs:8901-8939`)
  - a `.takeover-<N>` directory

  Replace LISTs `migrated.json` just before the seal, and again after it,
  before release. If an import committed in between, replace appends a
  `seal_revoked` line naming its attempt, with If-Match on the sealed ETag,
  deletes its successor, and refuses. A successor that can't all be deleted
  keeps its record, and the next replace of N deletes the rest. It doesn't restore the bytes at E: that
  would bring ETag E back and let another attempt cut at E seal the source
  again. The revoked log reads as migrated, which it is, and older builds
  keep refusing writes on the fence, which is also right for a migrated
  source.

  Import learns three refusals:
  - a log with any `session_superseded` line (free, since it already parses
    the log)
  - an attempt record at the source's current seq (one LIST)
  - a fence found by one more GET just before its marker PUT

  One round trip of exposure remains. A dead replace's seal still in flight
  could land on a source an import has just marked. Nothing is lost, because
  the import's copy is the live one.

**Import's unconditional marker.** This design routes new moves to replace
and leaves the marker as it is. Closing import's windows by construction
means making import commit by If-Match on the source log, or removing
import. Either is a follow-up.

**Torn pulls (koto#375).** Under cloud, replace never copies from a mirror.
It GETs every part from the bucket and hashes it against the log's last
`context_added` (read: `types.rs:1755-1767`) and the package index. Locally,
it hashes the source's files against the log, and a torn key refuses by
name. The remedy is to add the value again. Every file replace writes goes
through a temp file, fsync and rename, using a new `atomic_fs` helper. The
replacing host's new mirror is built in staging, never through
`force_pull_session`.

A torn pull therefore can't enter a package, and replace can't tear the
successor. Making the pull paths themselves atomic and hash-checked is
koto#375's own fix (read: `local.rs:1060`, `cloud.rs:6350`,
`sync.rs:777-893`). It's recommended, not a precondition.

**Progress.** On stderr, the first line names the successor, its id, its
place and whether the run is new or resumed. Then one line per stage,
`koto session replace: <stage> <done>/<total>`, throttled while copying. The
stages are checking, sweeping, copying, verifying, sealing, carrying and
releasing. On stdout, success adds `resumed`, `successor.place`, `swept` and,
for a loser at an equal cut, `winner`. A failure adds `sealed`, `stage`, the
successor, and `next: "koto session replace <N>"` whenever a re-run would
finish the job.

A clean cloud run costs four requests on top of Decision 1's order:

- one PUT for the record
- two LISTs of `migrated.json`
- one DELETE at release

No tick pays for the record, because no writer reads it.

#### Alternatives Considered

- **A successor id derived from the source id, the cut and the options.**
  Two hosts at one cut would then converge with no record. Rejected under
  driver 2: remove a released successor by hand, restore the source, replace
  the same cut again, and the old id comes back. Answers filed under the old
  id would then merge into the new session. Without the machine id, two hosts
  would also adopt one pending log with whichever host's surroundings landed
  first.
- **One exclusive intent per source, always resumed.** Rejected because two
  live runs from different cuts would write the same P' with unconditional
  context PUTs, and the stale one would read the winner's fence as its own.
  It's safe only with a timed lease, which breaks driver 7.
- **A fresh id every run, with earlier attempts swept first.** Rejected
  because a sweep can empty a live run's place between its check and its
  seal. Made safe with the deletion rule above, it's the chosen design
  without resume, and it re-copies a large session on every re-run.
- **A shared create-only commit claim between replace and import.**
  Rejected for now. Import's commit stays unconditional, so a claim left by a
  dead import host could never be shown safe to clear, and it would block
  replace with no remedy. It moves to the import follow-up.

### Decision 4: Refusals, restart, surroundings, the command, retention and the floor

Replace takes a session that stands alone, so it has to find every tie that
says otherwise. Finding each kind of tie costs a different amount:

- **Ties written in the source's own log are free**, because replace reads
  the log anyway:
  - a background run never settled (read: `unsettled_background_run`,
    `koto-session-reader/src/engine/types.rs:1259`)
  - an open pool wait (read: `open_waits`, `src/pool/guard.rs:194`)
  - a current wait (read: `current_wait`,
    `koto-session-reader/src/waits.rs:184`)
  - a fence (read: `superseded_by`, `persistence.rs:103`)
- **Ties held in host-local locks** take a probe on this host only (read:
  `src/session/tick_lock.rs`, `run_in_flight` in
  `src/engine/background.rs:861`).
- **Ties held by other sessions** take a scan. Children name their parent
  only in their own header, request records don't replicate (koto#970), and
  questions addressed to a session need the decision index.

Retention reads any log that isn't terminal as running and alive (read:
`src/session/inventory.rs:255-270`), so a seal has to be read as a stop or it
would inherit koto#583.

Key assumptions:

- Children of a session live under its own workspace prefix.
- The request-leg pointer is a host-local file the cloud push never carries
  (inferred). A replace on another host can't see it, so the command's guide
  says which ties are read on this host alone.
- Decision 1's seal sits on an object every write already reads. It does:
  the state log, and the packs marker in the decision areas.

#### Chosen: Refuse every tie by name; restart into a fresh log with the old one archived; read the seal as a stop

**Refusals.** Replace runs every check before it writes anything. Every tie
it finds goes into one refusal, `replace_not_alone` (exit 2), with a `ties`
array, so one run shows them all. The ties:

- **A running child, or one awaiting leg promotion.** That's a non-terminal
  session whose header names the source as parent, judged by move-aside's
  live-descendant test (read: `move_aside.rs:13-16`). It takes one listing of
  the workspace plus a header read per session, which is fine for a command
  people run rarely. The same listing finds `dispatched-by` links. Under
  the cloud backend a child can run on another host with no copy here, so
  replace also reads from the bucket each child the source's log registers,
  and each child those registered, one read each. A child it can't read
  refuses. A child whose result the source collected is read as well, and
  refuses when it can't be read or has been taken back out of its end. An
  import moves a session without its children, so the children are also
  looked for under the workspace each `session_imported` event names. A
  source that a later run of its name moved aside (`run` to `run_r1`) took
  its children with it, while its log keeps the names they were registered
  under. A child whose session id isn't at its registered name is looked
  for at the name the move gave it, which costs one more read per prefix.
- **A child the bucket has no log for** (`child_missing`, cloud backend
  only). A child's registration is written before the child exists, and a
  spawn counts as done even when the child's upload was refused. So a
  registered child with no log in the bucket may have been removed, may never
  have started, or may be running right now on a host that can't upload, and
  the parent's log reads the same for all three. Replace refuses it unless
  the parent recorded its result, whether or not the log says its task
  started, and names the prefixes it looked under. `--child-gone NAME`,
  repeatable, is the caller's word that the
  child has stopped. It takes the registered name of a child that is missing
  and nothing else: a name that is running (here or in the bucket), finished,
  unreadable or registered nowhere below the source refuses, and one refused
  name refuses them all with nothing written. The refusal says to check the
  host that ran the child first, and gives no command to paste.

  The named children are read once more just before the seal, so
  one that uploads during the copy refuses with nothing sealed. A window
  remains: koto can't see an upload another host still owes, so for those the
  flag is all there is. The names go on `session_absorbed` and in the output.
  A name can be registered more than once, and every session registered at it
  is looked for. A host gives a name out again when neither its own mirror
  nor the bucket has a session there, which says nothing about one still
  running on a host that couldn't upload it. The refusal makes one tie per
  name and says how many session ids the name has and which are missing;
  `--child-gone` speaks for all of the missing ones, and refuses while any
  session of that name runs or can't be read. The flag isn't one of the
  options a resume has to match: when the children it names differ from the
  ones a kept attempt was told of, that attempt is removed, its `--as` claim
  with it, and the replace starts again.

  The children of a child whose own log is missing can't be seen at all. For
  a missing child that refuses, that is why the refusal also asks about
  anything it started. For one whose result the parent collected there is no
  refusal, so a child it left running is passed over without a word:
  refusing there would block every parent whose finished children were
  cleaned up. Replacing the successor later asks about the same missing child
  again, except after `--restart`, whose log starts without the old
  registrations. The local backend has none of this: its store is the whole
  truth, so a child it doesn't hold was removed.
- **A parent:** the source's header names one.
- **An open request leg bound to the source** (`leg_keeps`, read:
  `session_prune.rs:486-532`), or an open request the source opened
  (`list_requests`, read: `request_store/mod.rs:995-1060`).
- **An open question** the source raised, holds something of
  (`question_holds`, read: `src/cli/session.rs:1532`), or that is addressed
  to it.
- **Waiters on the source**, and the source's own wait on another session.
- **A background run in flight**, and a pool queue wait.
- **State a replace doesn't carry** (`copies`): anything in `koto/children`,
  `koto/children-start-complete` or `koto/children-start-owed`, one tie per
  area. These hold the decision copies children sent the source, the marker
  that a superseded predecessor's copies arrived, and the signal that they
  are owed. They are written with no log line, so the package doesn't have
  them, and sealing the source would leave them behind. There is no way
  round this refusal yet: the copies and the marker don't clear by waiting.
  koto#1155 carries the areas and lifts the tie. For the same reason the
  seal's own condition can't see a copy arrive, so the areas are read again
  as the last read before the seal, on both backends. The narrow window
  that leaves is koto#1167.

States refuse under their own codes, each exit 2:

- `replace_source_sealed`, which names the successor
- `replace_source_superseded`
- `replace_source_migrated`
- `replace_source_is_anchor`
- `stale_state`, for `--expect-state`

A pin isn't a tie. It's carried, and the source's pin goes inert. A tick in
progress on this host is found by asking for the tick lock exclusively.
Replace waits `--wait SECS` for it (default 10), then refuses `session_busy`
(exit 1) with nothing written. A tick on another host is invisible to any
lock, so the seal's condition catches it. A check that can't be made refuses
`replace_unreadable`: exit 1 for the network, exit 3 for a corrupt object.

**Restart.** Without `--restart`, the successor's log is the source's events
byte for byte plus the replace event, under the same template. With
`--restart [--template PATH]`, the successor's log starts fresh at the
template's initial state. The source's log is kept whole as an archived part
under the old id, with its SHA-256, next to the old compiled template. Keys
and decisions carry the same way either way. `--expect-state S` is checked
against the same source read the seal is conditional on, so a source that
moves after the check makes the seal fail.

**Surroundings.** The successor's execution directory is where replace runs,
or `--execution-dir DIR`. Its origin names this store, and its command
environment is recorded from this process, as import does (read:
`cloud.rs:9580-9594`). The replace event keeps the old values for the
record.

**Command.**

```
koto session replace OLD [--as NEW] [--from WORKSPACE_PATH]
    [--restart [--template PATH]] [--trust-template] [--child-gone NAME]...
    [--expect-state STATE] [--execution-dir DIR] [--wait SECS]
```

It always prints one JSON object, as `import` and `init` do. Exit codes:

- 0: done
- 2: a refusal the caller acts on
- 1: a busy session or a network failure that a retry can clear
- 3: corrupt objects

**Retention.** `status_of` reads a log that holds a replaced seal as closed,
with a new close kind, `Replaced`, stopped at the seal's `at`. The source
then gets a stop instead of living forever, which fixes koto#583 for replace.
Prune removes everything but its tombstone once `retention.keep` has passed
and the successor is released; while the successor is pending, the source's
bulk is kept (Decision 3).
No `continues` relation is written. Nothing keeps the source for the
successor's sake, and nothing keeps the successor for the source's.

**Floor.** Replace needs four things from koto#669:

1. Builds older than the first one that honours the seal are refused before
   their first write, including the unconditional context PUTs and the
   create-only decision PUTs.
2. That refusal rides a read every write already makes, so a tick costs
   nothing extra.
3. The floor is released and in effect in the store before replace seals
   anything there.
4. Replace reads the floor once per run, and refuses `replace_floor_unmet`
   when it's missing or too low.

#### Alternatives Considered

- **Restart with a reset event inside the carried log.** Rejected because a
  log has one template hash in its header, so readers would read old states
  against the new template. An older build would also ignore the unknown
  reset and work out the old state.
- **Carry ties instead of refusing them.** Rejected because that's the later
  live-tree design. It also rests on request records that don't replicate
  (koto#970), so a carry across hosts would lose legs silently.
- **Treat a sealed source as migrated,** removed only once a prune rule
  proves the successor holds it. Rejected because it ties the source's
  removal to the successor and drops the source's stop from a hierarchy that
  still holds it.
- **A separate `koto session restart` verb.** Rejected because it would
  repeat every refusal, flag and recovery path for a difference of one
  choice.

### Decision 5: The chain read keeps its name

Decision 2 swaps `koto session chain`'s walk for a read of the header, and
left the command's name open. shirabe and scripts already call
`koto session chain --json`.

#### Chosen: Keep `koto session chain`, reading the absorbed list first

The verb keeps its name and JSON shape. It prints the header's absorbed
entries in order and then the session. It walks continues links only for a
supersede chain, while supersede exists. Callers see a longer, correct
chain and need no change.

#### Alternatives Considered

- **A new verb, such as `koto session lineage`.** Rejected because every
  caller would have to move, and the old verb would keep the 64-hop,
  local-only walk for the cases it gets wrong.

### Decision 6: Readers ship a release before writers

A seal, an absorbed header or a pending sentinel written today would be
misread by every build that predates them. The floor can only refuse builds
older than a release that already exists.

#### Chosen: The reader changes ship in a release of their own, and the floor names it

Implementation Phase 1 writes nothing new and ships first. The floor then
names that release. Replace's writes ship later, behind
`replace_floor_unmet`.

#### Alternatives Considered

- **Ship readers and writers in one release.** Rejected because a store
  shared by mixed builds would hold seals and headers that builds a single
  release older misread. The floor would then have to name the same release
  that first writes them, with no release that reads them safely in
  between.

## Decision Outcome

Decisions 1 to 4 make one operation, and Decisions 5 and 6 settle the chain
verb and the rollout order. `koto session replace N` checks that
N stands alone (Decision 4). It writes an attempt record beside N
(Decision 3). It copies N's past into a fresh session under a new id, at a
place worked out from that id (Decision 1). Before committing, it checks
the copy against a package index (Decision 2). The commit is the seal: one
If-Match PUT that appends a `replaced` fence to N's log at exactly the
version the package was cut from. A run that loses that PUT has changed
nothing. A run that wins it has committed, and running the same command
again, on any host, finishes the job.

After the seal, these steps finish the job:

- a packs marker that stops decision writes on the old copy
- a carry of any decision records written late
- on a second or later replace of the name, a forward line on the name's
  first log
- the release, which clears the successor's pending sentinel

The name stays N. Hosts that hold the successor's header go straight to it.
Hosts that hold the old copy, or no copy, meet the fence and follow it,
paying two extra requests once in most cases and at most four. Ticks at the
new place cost what they cost at any other place, and the pinned
nine-request `koto next` after `init` is unchanged.

These parts lean on each other:

- The synthetic place keeps stale and older writers away from the
  successor, so the seal can be the fence koto already honours rather than a
  new mechanism.
- The absorbed list goes in the successor's header, which is written
  create-only and released with If-Match. So the ids a successor vouches
  for are as protected as its log, and signed answers stay valid with
  nothing rewritten.
- The package index is compared with the receiving store, never with the
  route. The same check therefore holds inside one store, across a bucket,
  and later from a file.
- The attempt record makes every place findable through the source. That
  lets cleanup remove copies that were never sealed by a rule (their cut is
  behind the source's) instead of by age.
- Reading the seal as a stop gives the sealed source an ordinary retention
  clock. Its tombstone, the sealed log plus the packs marker, stays so that
  late hosts are still turned away.

The design adds no lock beyond each host's own, no lease and no clock. One
conditional write decides everything that crosses hosts.

The design depends on things it doesn't build:

- **The version floor (koto#669).** It's a precondition, because older
  builds can't be made to read a seal they predate.
- **A conditional import commit, or import's removal.** That's a follow-up.
  Until it lands, a one-round-trip window remains between replace and
  import, and it loses nothing.
- **Holder history (koto#664).** Absorbed entries stay thin until it lands.

Atomic, hash-checked pulls (koto#375) are recommended alongside, but aren't
required: replace never copies from a mirror.

## Solution Architecture

### Overview

`koto session replace N` runs as one command, in this order:

1. Check that N stands alone, then take a per-name host lock.
2. Write an attempt record beside N, then cut a package from N at the
   version E it just read.
3. Check the package against its index, then place it at a new place, P' or
   `(P, NEW)`: the successor's log first, create-only and pending, then the
   parts.
4. Seal N: one If-Match PUT on N's log at E, adding a `replaced` fence.
5. Write the packs marker, carry late decision records, and write the root
   forward when this isn't the name's first replace.
6. Release the successor and delete the attempt record.

On the local backend, steps 3 and 4 happen in a staging directory and end in
a directory swap under N's locks. Every writing command already meets the
seal through a read it already makes.

### What this settles

The open questions the design was asked to close, and where each is
answered:

- **The conditional commit write.** The seal is `put_state_if` with If-Match
  on the ETag the package was cut from. It never falls back to an
  unconditional write (Decision 1). The local backend's equivalent is the
  same append, made under N's locks after a byte comparison.
- **Torn pulls.** Replace never copies from a mirror under cloud. Every part
  is hashed against the log and the index, and replace writes every file
  atomically. The pull paths themselves stay koto#375's fix (Decision 3).
- **The tombstone.** It's the sealed log plus `ctx/koto/packs/replaced`, at
  every sealed place, and it's kept for good. Prune removes everything else
  (Decision 1).
- **Name reuse in the bucket's name index.** Each replace adds
  `koto-names/N/<P'>`. The root's entry stays because the tombstone stays,
  and no entry body is read (Decision 1).
- **Cleanup of copies never sealed.** The attempt record beside N names
  each copy. A copy is deleted once N's log has moved past its cut, or once
  its own run has released, and never on age (Decision 3).
- **The koto#818 lesson.** Nothing may seal a session another command has
  half done. Replace refuses a source that is migrated, half imported, being
  taken over, fenced or pending. Import and supersede learn to refuse a
  sealed or pending source (Decision 3).

### Components

**New code:**

- `src/cli/session_replace.rs` holds the command, its flags, the JSON
  output, the stderr progress lines and the exit codes. It reads the version
  floor once per run and refuses `replace_floor_unmet` before anything else.
  It handles `--wait` on the tick lock and the per-name lock, `--expect-state`
  against the cut, and `--trust-template` for the template's source.
- `src/session/replace/package.rs` holds the package index (`package.json`,
  versioned), the cut, and checks 1 to 6. It also folds the log's context
  keys, with `context_cleared` added. Its `cut` and `verify` take a store
  trait, so the same code checks a local directory, a bucket place and,
  later, an unpacked file.
- `src/session/replace/cloud.rs` holds the cloud store work:
  - attempt records
  - the `--as` target claim
  - placing parts and the pending log
  - the seal
  - the packs marker
  - the late-record carry
  - the root forward
  - the `migrated.json` checks before and after the seal, and the
    revocation line
  - the release

  The seal and the forward call `put_state_if` directly, never
  `put_state_stamped`.
- `src/session/replace/local.rs` stages into `.replace-<N>-<sid>/`, appends
  the seal under N's tick, state and manifest locks, swaps with
  `exchange_dirs`, and renames the old copy to `N_r<k>`.
- `src/engine/atomic_fs.rs` gains a file-replace helper: temp file, fsync,
  rename.

**Changed readers and writers:**

- **koto-session-reader header and events.**
  - `StateFileHeader` gains `absorbed` and `root`.
  - `SessionSuperseded` gains `place`, `root`, `attempt` and `package`, all
    optional.
  - Three new events: `session_absorbed`, `name_forwarded` and
    `seal_revoked`, the line the import undo appends.
  - The `schema_version = u32::MAX` pending sentinel gets its own message:
    "replace in progress; run replace again".
- **Decisions.** `koto-session-reader/src/decisions/entry.rs`,
  `src/decisions/read.rs` and `validate_stored` take an own-id set (the
  header id plus every absorbed pair). They gain the
  `koto/copies/<recorder id>/<record id>` area and its validator. The
  question index maps absorbed ids, and `Runs::stands_for` counts absorbed
  names. `decisions raised` reads the session alone.
- **`koto session chain`** keeps its name. It prints the header's absorbed
  entries and then the session, and walks continues links only for
  supersede chains (Decision 5).
- **Writer checks.**
  - Every local writer records the header's session id at first read and
    refuses when the header under its lock names another. The record of
    first reads lives in `src/session/id_check.rs`, and the check includes
    `fence_locally`.
  - Decision verbs make one fresh listing after their create-only PUT, then
    handle a seal they find there (Decision 1).
- **Resolution.** The cloud pull path re-targets from a fence's `place`, or
  the root's last `name_forwarded`, before a batch opens, and calls
  `forget_probe`. Fleet walks from a seat and answer delivery follow it.
  A place is adopted only after the checks in Security Considerations.
- **Retention.**
  - `status_of` (`src/session/inventory.rs`) reads a replaced seal as close
    kind `Replaced`, stopped at the seal's `at`.
  - `deletable_keys` keeps the tombstone.
  - Prune and cleanup apply Decision 3's deletion rule to attempts. They
    keep a sealed source's bulk while its successor is pending, and they
    remove the bulk at each absorbed place once `retention.keep` has passed. Cleanup
    deletes an attempt's place only after the checks in Security
    Considerations.
- **Index audit and the dashboard** (`src/session/index_audit.rs`,
  `src/session/remote_feed.rs`) recognise a synthetic prefix by the header's
  or summary's `root`, and group by it instead of reading P' as a workspace.
- **Decision listings** read the packs marker as "replaced; read the
  successor" rather than a generic problem. That gives the sealed source's
  `koto decisions` and local supersede's refusal a clear message.
- **Import and supersede.**
  - Import refuses a fenced log, an attempt record at the source's current
    seq, and a fence found just before its marker.
  - Supersede's cloud loser path reports `session_replaced`.

### Key interfaces

```
koto session replace OLD [--as NEW] [--from WORKSPACE_PATH]
    [--restart [--template PATH]] [--trust-template] [--child-gone NAME]...
    [--expect-state STATE] [--execution-dir DIR] [--wait SECS]
```

On success it prints `{"replaced": true, "successor": {"name", "id",
"place"}, "source": {"name", "id"}, "restart", "template", "resumed",
"swept", "children_gone"?, "winner"?}`, and exits 0. A refusal prints
`{"error": {"code", "message", "sealed", "stage", "successor"?, "next"?,
"ties"?, "children"?}, "command": "session replace"}`. The new error codes
are:

- exit 2: `replace_not_alone`, `replace_source_sealed`,
  `replace_source_superseded`, `replace_source_migrated`,
  `replace_source_is_anchor`, `replace_name_taken`, `replace_floor_unmet`,
  `replace_child_not_missing`, plus the existing `stale_state`
- exit 1: `session_busy`, and `replace_unreadable` when the network is the
  cause
- exit 3: `replace_unreadable` when an object is corrupt

All of them go in `docs/reference/error-codes.md`.

The objects:

| Object | Where | Written | Kept |
|---|---|---|---|
| Attempt record `replace/<sid>.json` | `<P>/N/` (local: the staging directory's name) | create-only, the run's first write; `place_clean` added by If-Match | until the deletion rule or the run's release |
| Target claim `replace-target.json` | `<P>/NEW/`, `--as` only | create-only | until release |
| Successor log, pending | `<P'>/N/` or `<P>/NEW/` | create-only, before any part | released by an If-Match header-only PUT |
| Seal (`session_superseded`, `replaced: true`) | the source log | If-Match E | for good, as the tombstone |
| `ctx/koto/packs/replaced` | the source | create-only | for good, as the tombstone |
| `name_forwarded` line | the root log | If-Match on the root's ETag | for good |
| `koto-names/N/<P'>` | the bucket | `ensure_indexed`, before the successor's log | while the place holds a log |

The header field `absorbed` is a list of `{name, session_id, kind, store,
from, until, through_seq, held_by, replaced_by, package}`. `root` is
`{prefix, name}`. `session_absorbed` repeats the newest entry and records
the old surroundings (`from_workspace`, `from_execution_dir`,
`command_environment`) along with `restart`, plus the archived log's id and
hash when `--restart` is used, and `children_gone`, the names given with
`--child-gone`, left out when there are none.

### Data flow

```
check ties and states ── refuse with every tie named
  │
attempt record (create-only) ─── the only pointer to P' until the log lands
  │
cut at E: package index from N's log, ctx, decision areas, aimed index, template
  │
verify checks 1-6 against the receiving store
  │
successor log, create-only, schema_version = MAX (pending)
  │
LIST the place ── another session's files? delete the log, refuse : note `place_clean`
  │
place parts at P' (hash before PUT; Content-MD5) ── resume skips good parts
  │
LIST migrated.json ── read the --child-gone children again ── SEAL: If-Match E on N's log ── 412: re-read, own fence? continue : refuse
  │
packs marker ── re-list decision areas, carry late records ── root forward (k >= 2)
  │
LIST migrated.json (revoke if an import landed) ── release (If-Match header PUT) ── delete record
```

A writer on another host meets the seal like this:

```
koto next on a stale host ── probe sees a moved ETag ── pull GETs the sealed log
  ── append refuses on the local fence, naming N at P'
  ── the next command re-targets to P' (at most +4 requests once)
```

## Implementation Approach

The version floor (koto#669) comes first, from outside this design. It has
to name a release at or above the one that ships Phase 1. Phase 3 starts
only once that floor is released and the release it names is out; the
command's floor check makes that hold in each store, not just in the plan.

### Phase 1: Readers that understand a replace

Every build has to understand a replace before any build can write one.
This phase writes nothing new to any store. It ships in a release before
Phase 3, and the floor names that release.

Deliverables:

- the header fields, the additive fence fields, `session_absorbed`,
  `name_forwarded` and `seal_revoked` in koto-session-reader
- the pending-sentinel message
- the decision readers' own-id set, the `koto/copies/` area, the question
  index's absorbed map and `Runs::stands_for`
- the `Replaced` close kind in `status_of` and the hierarchy judge, and
  tombstone keys in `deletable_keys`
- the session-id check under local locks, including `fence_locally`
- the supersede loser-path fix and import's three refusals
- packs-marker messages in the decision listings
- `root`-aware index audit and dashboard grouping

### Phase 2: The package

The package builder and checker, with the context fold fix and the
`atomic_fs` file-replace helper, in `src/session/replace/package.rs`. Unit
tests cut and verify a local store and the in-process fake bucket. They show
a torn key refusing by name, and the second-hop decision case reading in
effect.

### Phase 3: Local replace

The command and its refusals, the attempt staging directory, the swap and
the per-name lock, on the local backend only. Local fault seams, like
import's `KOTO_TEST_IMPORT_FAULT`, drive the crash tests. Tests:

- a kill at each local crash point
- a waiting process refused by session id
- `--restart` with the archived log
- `koto session chain` reading the absorbed list

### Phase 4: Cloud replace

The attempt records, the target claim, placing parts, the seal, the carry,
the `migrated.json` checks and the revocation line, and the release. Fault seams like
import's `KOTO_TEST_IMPORT_FAULT` drive the tests:

- a kill at each cloud crash point
- two hosts at an equal cut and at different cuts
- replace against supersede, both ways
- an import marker landing between the seal and release, and the
  revocation line that answers it
- a re-run after stdout was lost
- a steady tick at P' with the same requests as at an own prefix, and the
  pinned nine after `init`

### Phase 5: Name resolution

The pull-path re-target, the root forward, and fleet and answer-delivery
resolution. Tests:

- a host with no copy, after one replace and after many
- a host several replaces behind
- the index fallback with the root deleted by hand
- a stale host re-PUTting the pending header after release

### Phase 6: Retention and cleanup

The deletion rule in prune and cleanup, for attempt records, `--as` claims
and local staging directories; keeping the bulk while a successor is
pending; and removing the bulk at absorbed places.

Phases 4 to 6 ship in one release. Until resolution and cleanup are in, a
host with no copy couldn't follow a replace and attempts would have no
cleanup, so the cloud verb stays behind `replace_floor_unmet` until all
three land. Phase 4's tests that need a second host to follow the replace
run once Phase 5 is in.

### Phase 7: Skills and docs

These change:

- `koto-user` and `koto-adhoc`: replace, its refusals and its JSON
- the error-codes reference
- the cloud sync guide's import section, which points new moves at replace

`koto-author` is checked and probably unchanged. Docs name `koto session
replace` only once the verb exists, so `tests/doc_names` keeps passing. The
evals run per the repo's skill rules.

### Related work

- **koto#669, the version floor:** a precondition, as above.
- **#1035, a session's working directory as a setting (open design PR):**
  it uses the same `origin.store.prefix` field and adds a pointer under a
  new directory's prefix so another host finds a run. Replace's resolution
  (a fence `place` and the root forward) and that pointer both answer "where
  does this name live now". They should share one reader in `located_probe`,
  and one rule that a recorded place wins over the directory hash. Whichever
  lands second adapts to the first.
- **#1034, a parent holds the list of its children (merged design):** replace
  refuses parents and children today. The later live-tree design builds on
  that list.
- **#1023, a successor acting on its taken-over anchor's questions (open
  PR):** it works on the supersede path and stamps `stood_for`. Replace
  refuses open questions, and absorbed ids cover the stand-alone case. The
  two should agree on how a successor stands for an earlier id.
- **#1039, holding a session made outside the anchor's workspace (open
  PR):** replace settles held-by links by the caller's `KOTO_ANCHOR`, and
  should follow #1039's workspace rule.
- **#313, an import verb with a migrated marker:** replace takes over moves
  between hosts. Import's conditional commit, or its removal, is a follow-up.
- **#585, a same-name replace that doesn't say which close released a
  session:** that concerns `init --replace-terminal`, which this design
  doesn't change.
- **Also related:** koto#375 (atomic pulls, recommended), koto#745 (cost and
  progress), koto#664 (holder history), koto#583 (fixed for replace only),
  koto#891 (the chain read no longer reads whole logs for replace),
  koto#970 (requests opened on another host can't be checked, and are
  reported as unchecked).
- **New tests** use the isolated harness #1042 introduces. They avoid the
  shared-home patterns behind the open flaky-test issues.

## Security Considerations

**Trust model.** koto treats a bucket as one trust domain. Anyone who can
write to it can already rewrite any session's log, context and decisions,
and the owner attestations are the only signed claims. Replace keeps that
model. What it adds are bucket reads whose contents drive deletion, routing
and identity, and the rules below stop a planted object from reaching
further than its planter could already reach by writing directly. They
check origin where koto has a way to: a successor's place is bound to its
id by a hash, and an old session's own seal vouches for its successor.
Where it has none, the claim stays inside the trust domain, and the design
says so.

**Cleanup steered by a planted attempt record.** Cleanup deletes the place
an attempt names, so a record naming another session's prefix could delete
that session. The rules:

- A record is read only if its name parses as `<uuid>.json`.
- P' is recomputed from the `sid` and never read from the body.
- Objects at P' are deleted only when P' holds no log, or a pending log
  whose header names that `sid` and `root = (P, N)`. That's on top of
  Decision 3's rule that the attempt's cut is behind the source.

`--as` claims and local `.replace-<N>-<sid>/` staging directories follow
the same rule, keyed by the same `sid`. Cleanup and prune remove them when
their attempt goes, so an abandoned copy doesn't keep copied secrets around
indefinitely.

**Resolution redirected by a forged fence or forward.** A host adopts a new
place only when all of these hold:

- For a synthetic place, the prefix equals `H(by_session_id)`, the hash
  that P' is built from. A planter can't choose the prefix without also
  choosing the id it's bound to.
- The header's `session_id` equals the fence's or forward's
  `by_session_id`.
- The header's `root` is `(P, N)`.
- Its last absorbed entry carries the package digest the fence or forward
  names. For a fence, that entry also names the session the fence was read
  from. A forward is read from the root, which is the last entry only after
  one replace, so for a forward the root's session id has to appear somewhere
  in `absorbed`.
- It isn't pending.

The same check applies when the root's log is gone and a host finds the name
through the name index: a copy there is taken only when its prefix is
`H(session_id)` of its own header, its `root` is `(P, N)`, it lists at least
one absorbed session and it isn't pending. A sealed copy found that way is
followed on like any seal. A pending successor is never taken. Running the
replace again on the host that made it releases the successor, including
after a pending header was planted on it again once it was released: the
rerun releases only a successor the root's seal or newest forward names, by
session id and place.

A planter who writes a matching fence and a matching successor is writing
sessions directly, which the trust model already allows. #1035's pointer
needs the same check, and the two should share it.

**Absorbed ids claimed by a forged header.** The rules for who may claim an
id:

- A session's header id always beats an absorbed claim to the same id.
- An absorbed claim is used only when the original session is gone, or when
  its log holds a replaced seal whose `by_session_id` is the claimant and
  whose package digest matches the claim's entry.
- When two claims to an id whose original is gone can't be told apart, the
  question index reports both and maps neither.

Copied bodies are read from the claimant's own areas, and attestations still
verify against the raiser id they sign. A forged claim can therefore show a
victim's decisions inside the forger's session, which a bucket writer could
do anyway. It can't make answers aimed at a live session go elsewhere, and
it can't forge a signature.

**Names read from the bucket.** Every name replace takes from a listing or
an index is validated before it's used as a key or a path:

- aimed-index entries and recorder ids must be UUIDs
- decision ids must match their validator
- context keys must pass the existing key rules
- object keys must lie under the listed prefix

An entry that fails is skipped and named in the output, never copied.

**Integrity of parts.** Each part is hashed against the log and the package
index, and rust-s3's Content-MD5 catches corruption in transit. That gives
integrity, not authenticity. The template comes from this machine's cache,
or from the bucket only under `--trust-template`, as import does today.

**Local files.** The new `atomic_fs` file-replace helper creates its temp
files with the target's mode, 0600 for context and decision files, and
staging directories with 0700, the modes the local store uses today. Staging
names come from a validated session name and a UUID.

**Unsigned person answers.** The "verified here" note is a host-local
sidecar, not part of a copied entry. Replace re-seals it on the replacing
host for each note that still verifies there, and copies none, so no other
host gains trust it never checked.

**Permissions.** Under cloud, replace needs:

- GET and LIST on the source's prefix and on `koto-aimed/` for the source's
  ids
- PUT on the target prefix
- conditional PUT (If-Match and If-None-Match) on the source log, the root
  log and the successor log
- PUT under `koto-names/`
- DELETE on its own attempt record and claim, and on its own place when it
  loses
- in cleanup, DELETE on places that pass the checks above

That's more than import needs, which has no conditional PUT on the source
and no DELETE on other places. A bucket policy that allows import may refuse
replace, and replace reports the refused request by name. Locally it works
only on the user's own files under the koto home. The store guard keeps
replace inside the store the session records.

**Data exposure.** The successor copies every context key, secrets
included, plus answers other sessions aimed at the source, into a new place
in the same store under the same access control. The kept
command-environment record holds variable names and the fixed `PATH`,
`HOME` and `XDG_CONFIG_HOME` values, not secret values.

**Residual risk.**

- **The floor is unauthenticated.** Anyone with write access can lower it
  in the store. Its integrity belongs to koto#669.
- **Import overlap.** Until import commits conditionally, one round trip
  remains in which a dead replace's seal can land on a source an import has
  just marked. Nothing is lost, and the revocation line keeps it from
  becoming two live successors.
- **Copied secrets linger.** A secret lives at both places until prune
  removes the source's bulk after `retention.keep`. Copies that are never
  sealed are removed only when cleanup or prune reaches them through the
  source.
- **Some fields are records, not proof.** The `actor` and the machine id in
  the seal and the absorbed entries are unauthenticated. They aren't used
  for any decision.
- **Planted records can block import.** A planted attempt record at the
  source's current cut makes import refuse until the source moves on.
  Import names the record so it can be removed.

## Consequences

### Positive

- **A successor is whole and stands on its own.** It reads its own past,
  signed answers included, with every earlier session removed. It needs no
  walk back, no hop cap and no host-local chain.
- **A replace commits at exactly one point.** Before the seal, the source
  is untouched. After it, the same command on any host finishes the job. No
  lock spans hosts, and no lease or clock is involved.
- **The name keeps reaching the live session after any number of
  replaces.** That holds inside one workspace and on the local backend, and
  a tick at the new place costs what it costs today.
- **A stale or older writer can't reach the successor.** It lands in the
  dead source or is refused there.
- **Re-runs are cheap.** One after a dropped connection moves only what's
  missing, and the stderr progress lines answer koto#745's "is it still
  working".
- **A sealed source gets an ordinary retention clock.** That fixes
  koto#583 for replace.
- **Imported sessions come out whole.** Running them through replace fixes
  import's one-hop decision loss.

### Negative

- **Each replace leaves a tombstone, and a new 16-hex top-level prefix
  under cloud.** Neither is ever removed. An undeclared bucket's sweeps fan
  out over more prefixes.
- **Replace is costly on purpose.** The tie scan reads every header in the
  workspace, and the copy is a real copy: about two requests per key, as
  with import. It's fine by hand and wrong in a loop.
- **Older builds have limits.** Builds older than v0.31.0, on a host whose
  mirror was swapped, would write over the root tombstone. Builds older
  than the floor can't be refused at all. Both rest on koto#669.
- **One round trip of exposure stays between replace and import** until
  import commits conditionally.
- **The sealed source stops answering for itself.** Its decision listing
  reads "replaced" rather than its records, so anyone reading the old copy
  has to go to the successor.
- **A successor that's never finished blocks import at its cut** until
  someone runs replace again or the source moves on.
- **The first replace of a name doesn't write the root forward.** Hosts
  catching up through an intermediate place take one more hop.
- **Several readers change at once:** headers, decision readers, retention,
  resolution, index audit and the dashboard. They have to ship together, a
  release ahead of the writer.

### Mitigations

- **Tombstones are small.** A tombstone is a header, a seal and any
  forwards, so it can be compacted once retention has passed. Declaring
  the bucket keeps sweeps contained, and summaries carry `root` so the
  dashboard groups a name's places together.
- **The cost is documented.** The docs and the `koto-user` skill say
  replace is a by-hand command with a full scan. Resume keeps re-runs from
  paying twice.
- **The floor is a hard precondition.** Replace refuses
  `replace_floor_unmet` until koto#669 is in effect in the store.
- **The import window loses nothing,** because the import's copy is the
  live one. The follow-up that makes import commit by If-Match on the
  source log closes the window.
- **Pending successors stay visible.** The sentinel's message and the
  `next` field tell the caller to run replace again. The attempt record
  makes each pending successor findable through the source, and
  `koto session cleanup` removes the ones that can never seal.
- **The rollout order covers mixed builds.** The reader changes ship first
  (Decision 6), so the floor can name a release that reads everything a
  replace writes.
