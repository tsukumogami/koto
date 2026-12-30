---
schema: design/v1
status: Proposed
problem: |
  Several hosts write one shared cloud bucket, and nothing in the bucket says
  which koto releases may write it. An older build keeps writing in the
  layout it knows, so the name index can't be declared complete until an
  operator checks every host's version by hand, and session replace
  (DESIGN-session-replace.md) can't seal anything until builds too old to
  honour a seal are refused before their first write. koto#669 asks for a
  minimum version recorded in the bucket, a refusal that names it, and a
  floor that only moves when someone raises it on purpose.
decision: |
  The floor is the highest of a set of empty root keys named
  koto-floor.v1.<X.Y.Z>, and its LastModified is the raise time. A koto
  process about to write the bucket reads the floor from a host memo
  (cloud-floor.json) while it's younger than 300 seconds, and with one
  listing otherwise. A CLI pre-check keyed on the store guard's verb
  classification refuses a build below the floor with version_floor_unmet,
  exit 3, before any local or bucket write. A gated bucket type that every
  bucket write goes through checks it again as a backstop. An operator
  moves the floor with koto session floor raise (idempotent, refusing a
  version its own build doesn't meet) or lower (exempt from the floor, for
  recovery), and show reports it. A shared helper, floor_effect, tells
  session replace when a floor is in effect on the bucket's clock: 300
  seconds plus a 180-second margin after the raise.
rationale: |
  No read the tick already makes is bucket-wide, so the floor can't ride
  one. A memo with a fixed window keeps the pinned nine-request tick at nine
  on a warm host and gives replace a stated staleness bound. Root key names
  with no slash cost one listing, are invisible to older builds' root
  listings, and let a raise be one create-only PUT with no compare-and-swap.
  A pre-check alone would miss writes that start before any verb runs, and
  a gate alone would refuse after local appends and actions, so the design
  uses both, as the store guard does. Judging "in effect" on the bucket's
  clock removes host skew. The floor can't refuse builds older than the
  release that ships it, and it isn't signed. Both limits are stated, and
  both match the rest of the bucket's trust model.
upstream: docs/briefs/BRIEF-bucket-version-floor.md
---

# DESIGN: Bucket version floor

## Status

Proposed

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

### Decision 1: Where the floor lives and how a writer reads it

Every read the pinned tick makes is a listing scoped to one session: the
probe of `<p>/<id>/`, two listings of `version.json` (the batch's version
guard and the flush) and one of `migrated.json`. So no bucket-wide record
can ride a request the tick already sends, and keeping the tick at nine
comes down to a host-side memo whose window a warm host is inside. The
pinned test's host runs `koto init` first (`tests/store_mismatch_test.rs:208`),
which would read the floor and warm the memo.

Three facts shape the read. rust-s3 retries every error status on a GET
after a one-second sleep, so a GET of an absent key costs two requests and a
second; that's why `read_declaration` lists the exact key before it GETs
(`src/session/name_index.rs:198-224`). Every root-level listing koto makes
(the index audit walk, `top_level_prefixes`, the aimed backfill, the
dashboard's workspace read) uses delimiter `/` and keeps only common
prefixes that pass `is_workspace_prefix`, so a root object whose name has no
slash is invisible to every build. And koto has no daemon, but a tick can
poll for minutes between opening its batch and flushing it
(`src/cli/mod.rs:9565`), so a check made only at the first write can be
older than any window by the last.

Key assumptions:

- The stores koto supports give strong read-after-write consistency for
  listings, as AWS S3 and R2 do. If not, a raise binds later by the store's
  listing lag, which the margin in Decision 3 has to cover.
- Hosts whose credentials don't reach the bucket root get one more grant
  (ListBucket with `s3:prefix` `koto-floor.`) when they upgrade. If not,
  their pushes are withheld as `credentials_rejected`: nothing is lost, but
  their writes stay owed. Prefix-only credentials already fail today on a
  new session's first index-entry PUT.
- 300 seconds is acceptable both as the time a raise takes to bind every
  floor-aware host and as part of replace's wait after a raise.

#### Chosen: Root keys `koto-floor.v1.<X.Y.Z>`, read by one listing and remembered on the host for 300 seconds

Each raise writes an empty object at the bucket root named
`koto-floor.v1.<X>.<Y>.<Z>`, for example `koto-floor.v1.0.58.0`. Each part
is a decimal integer with no leading zero. `v1` is the floor format. The
floor is the numeric maximum of the valid keys, and that key's LastModified
is the raise time on the bucket's own clock. Keys only accumulate: two
concurrent raises both land and the higher wins, and lowering deletes keys
on purpose (Decision 3). The whole `koto-floor.` name space is reserved.

A writing process reads the floor with one listing of prefix `koto-floor.`
and no delimiter: one request whether a floor exists or not, with no body to
fetch and no 404 retry. The answer goes into `cloud-floor.json` beside
`cloud-index.json` in the koto home, a small versioned map keyed by endpoint
(userinfo stripped) and bucket. Each entry holds the raw keys from the last
answered listing and `read_at`, the host time the listing was sent, so it
records the floor and not a verdict: a host upgraded in place passes on its
next command with no request. Only answered listings are recorded, and a
`read_at` in the future counts as expired.

The process consults the floor before its first bucket write and after the
offline, no-bucket and store-guard refusals. A memo entry younger than
`FLOOR_WINDOW` (300 seconds, compiled in; a setting may lower it, tests use
0, nothing raises it) answers with no request. Before any later write the
process checks again if its answer has aged past the window, which closes
the polling gap at one request, only on a tick that polls that long.

What each answer means for a write:

- **No keys:** no floor; writes proceed.
- **A floor this build meets:** writes proceed. Releases compare on the
  numeric `X.Y.Z`: `0.58.0` and `0.58.0-dev+<hash>` (commits after the
  v0.58.0 tag, per `build.rs`) meet 0.58.0, a bare `0.58.1-dev` (Cargo's
  version between releases) meets 0.58.0 but not 0.58.1, and `unknown`
  meets no floor.
- **A floor this build doesn't meet:** refused before anything is sent
  (Decision 2).
- **A `v1.` key that doesn't parse, any other format (`koto-floor.v2.`), or
  a truncated page:** this build can't tell what the floor says, so it fails
  closed and names the key. A later format change bumps the segment and
  stops every v1 build; that's the room left for one, with no migration
  machinery built now. None of these is remembered.
- **401 or 403:** fails closed as `credentials_rejected`, naming the grant.
  Not remembered, so a new grant works on the next command.
- **No answer** (connection failure, timeout, 5xx): the same path the
  version guard takes today. Pushes are withheld, the write stays on this
  host and owed, nothing is sent, and the command ends `push_owed`, exit 3.
  A stale memo never stands in for a failed read. One attempt per command,
  so the failing-tick cap of twice nine requests holds. A listing cut off
  by the end time of a holds pointer's write doesn't count as that attempt:
  the pointer isn't sent, and the command's next write asks once more.

#### Alternatives Considered

- **A root JSON object, `koto-floor.json`.** Rejected because every refresh
  once a floor exists costs a listing and a capped GET, and a raise needs a
  read and an If-Match write, with an overwrite that loses the previous
  value. It's an acceptable fallback; the window, memo and failure handling
  would carry over unchanged.
- **Keys under a `koto-floor/` prefix.** Same benefits, but older builds'
  `koto session index audit` would print another "skipped" line for the new
  common prefix. The no-slash form avoids it at no cost.
- **A record in each workspace prefix.** Rejected because a raise fans out
  to every prefix and can half-fail, and a prefix created after the raise,
  possibly by an older build, has no floor.
- **Folding the floor into `koto-names/_complete`.** Rejected because any
  object there that parses makes index-aware builds trust index misses on a
  bucket that may not be complete, and audit, declare and revoke overwrite
  or delete that object.
- **A key an existing tick listing returns.** Rejected because every tick
  listing is scoped to one session, so the floor would have to live in every
  session, and new sessions would carry none.
- **A GET on every writing process, no memo.** Rejected because it takes the
  pinned tick from nine requests to ten.
- **A floor recorded inside each session.** Rejected for the fan-out reason:
  a new session starts without it, and a build below the floor can create
  one and write it freely.

### Decision 2: Where the check sits and what a refused build sees

Writes start before any verb body runs. `build_backend` runs `fleet::ensure`
(the host's store migration and owed pointers) for every cloud command that
isn't offline, then the settle push for what an earlier command left owed.
A tick appends locally, runs its gates and default actions, and pushes at
the batch flush on its way out. So a check that rides `open_batch` or the
push comes after local writes and after commands with outside effects. The
store guard already solved this shape: an exhaustive CLI classification
makes the refusal early and well formed, and a storage-layer refusal
catches anything the classification got wrong.

Key assumptions:

- Decision 1 gives the process one floor answer the CLI can ask for before
  dispatch, at no request while the memo is fresh.
- A build whose own version doesn't parse as a release is below any floor
  that's set, so a hand-built binary can't write a floored bucket by
  accident.

#### Chosen: A CLI pre-check plus one gated bucket type, as the store guard does

The pre-check runs in `run_command` beside `refuse_if_store_mismatch`,
before `build_backend`, so it comes before `fleet::ensure`, the settle push,
gates, actions and the first local append. It applies when the resolved
store is cloud and `classify` doesn't return `ReadOnly`: both `Writes` and
`Unguarded`, because several unguarded verbs write the bucket (`koto init`
with no parent, import, recover, prune, `koto workflows publish`, the aimed
backfill, `koto session index declare`). A verb that writes only host-local
files, such as `koto session mode set`, is an explicit exemption in the same
match, so a new verb still can't compile until someone decides. Under
`--offline` the pre-check reads the memo only: it refuses when the memo says
the build is below the floor, and otherwise lets the offline write land
locally and stay owed, for the next online command to push through the gate.

When the pre-check can't get an answer (no memo entry young enough and a
listing that fails), it doesn't refuse. It records "no answer" as the
process's floor answer, and the gate then withholds every bucket write in
that process, so the command behaves exactly as it does today on an
unreachable bucket: it runs on this host, sends no write, and ends
`push_owed`, exit 3, with the writes owed. The next command that gets an
answer pushes them through the gate, or refuses if it's below the floor.
So "before the first write" means before the first bucket write in every
case, and before the first local write whenever the floor answered.

The gate is a wrapper type that replaces the raw `s3::Bucket` everywhere
koto holds one: `create_bucket` returns it, and `CloudBackend::with_parts`,
`src/session/sync.rs`, `src/session/cloud_continues.rs`, the index commands
and the fleet module take it. Reads pass through. Every write method (each
PUT form, the conditional PUTs, DELETE) checks read-only, offline and the
floor in one place before it sends, so `refuse_if_read_only` and
`refuse_if_offline` move into it. With the raw type out of reach, a new
write site can't skip the check; the compiler holds that, as it holds
`classify`. The flush, `koto session flush`, the settle push,
`fleet::ensure`, owed index entries, pins, decisions and aimed pointers all
go through it.

A refused build sees one JSON object on stdout, exit 3, with nothing written
locally and no write request sent:

```json
{"error":"version_floor_unmet: this koto is 0.57.2 and bucket team-sessions only accepts writes from 0.58.0 or later; nothing was written. Upgrade koto and run the command again (koto session floor show prints the floor); reads still work","code":"version_floor_unmet","applied":false,"running":"0.57.2","floor":"0.58.0","bucket":"team-sessions","upgrade":"curl -fsSL https://raw.githubusercontent.com/tsukumogami/koto/main/install.sh | bash"}
```

The text is fixed apart from the two versions and the bucket name; no
endpoint, key or bucket reply goes in it. `report_failure` finds the typed
refusal anywhere in an error's chain, as it finds `store_mismatch`, so a
refusal raised deep in the storage layer prints the same object.

The gate's own refusal is the backstop, for a verb the pre-check didn't
cover or a floor that rose while the command ran. It can come after a local
append, so the object then carries `applied: true`, and the push is noted
as refused, like `session_superseded`, not as an owed push the same build
should retry. The local copy stays; a build at or above the floor pushes it
later, and that build honours any seal the bucket holds. The bucket never
sees a write from the refused build either way.

Child processes need nothing special. A gate or action that runs koto is
its own process with its own pre-check from the same host memo, and its
writes defer to the enclosing tick's push, which passes the tick's gate.

Exit 3 puts the refusal with `store_mismatch` and `cloud_bucket_unset`: the
fix is a different binary on the host, not a different input. Replace's
`replace_floor_unmet` stays exit 2, because there the fix is a koto command
against the store.

#### Alternatives Considered

- **The CLI pre-check alone.** Rejected because writes start in
  `build_backend` for read verbs too, and a misclassified verb or a library
  caller would write unchecked.
- **The storage-layer gate alone.** Rejected because it refuses at the
  push, after a tick has appended and run gates and actions with outside
  effects, so "nothing changed" can't be said.
- **A check in `CloudBackend::new`.** Rejected because the constructor
  can't tell readers from writers, and `bucket_reader`, `with_parts` and the
  buckets the index commands build never pass through it.
- **Beside the migration and version checks in `open_batch`.** Rejected
  because it gates only a tick's deferred writes. Decision PUTs, index
  entries, pins and `fleet::ensure` never pass it, and it fires after local
  appends and actions.

### Decision 3: How the floor moves, and how replace learns it's in effect

One write that passed its floor check can still reach the bucket later:
the request timeout is 60 seconds (`src/session/cloud.rs:314`), and rust-s3
retries a failed request once after a one-second sleep, so a PUT can land
about 121 seconds after its check. Every GET answer carries the bucket's
`Date` header, which gives koto the bucket's "now" without writing anything.
The index audit already keeps operator timing on the bucket's clock for the
same reason (`src/session/index_audit.rs:13-21`).

Key assumptions:

- The store's frontends share one clock to within a few seconds, so a
  GET's `Date` can be compared with a key's LastModified. The margin's
  minute of slack covers a small difference.
- No host steps its clock backwards in the middle of a window. A backward
  step after a floor read stretches that host's trust in the old answer by
  the size of the step, and no fixed margin bounds it.
- `raise` can't check that every host runs the release it names, because
  the bucket records no host's release. That's the operator's check.

#### Chosen: `koto session floor show|raise|lower`, an idempotent raise, a recovery-only exemption for lower, and a shared bucket-clock helper

The verbs are a sibling group of `koto session index`, in
`src/cli/session_floor.rs`, and copy its conventions: resolve the bucket,
refuse the local backend and `--offline` with exit 2 before any request,
print the plan, ask `[y/N]` unless given `--yes`, write each request once,
exit 3 when the bucket doesn't answer. All three list the floor live,
paging through the whole prefix rather than stopping at the write path's
one page, so a flooded prefix can still be shown and cleared, and they
never use the memo; after a write lands they record the new listing in this
host's memo, so the raising host is bound at once and others within the
window.

- **`show [--json]`** is `ReadOnly`, so a build below the floor can read
  it. It lists the floor and, when there is one, GETs the winning key for
  the bucket's `Date`. With `--json` it prints `bucket`, `floor`, `key`,
  `raised_at`, `effective_at`, `bucket_now`, `in_effect`, `window_secs`,
  `margin_secs`, `keys`, `unreadable`, `running` and `meets`. A floor-less
  bucket prints nulls and `in_effect: false`; an unreadable key is listed
  under `unreadable` with `floor` null. It exits 0 whenever the bucket
  answered.
- **`raise <X.Y.Z> [--yes]`** refuses a malformed version (exit 2, before
  any request) and a version the running build doesn't meet
  (`floor_above_build`, exit 2): a raise the raising host can't pass proves
  nothing about any other host and locks it out on its next write. It
  refuses a bucket holding an unreadable key, naming it. When the floor
  already meets X it writes nothing and exits 0, since raise means "make
  the floor at least X" and a rollout script run twice shouldn't fail.
  Otherwise it prints `will PUT koto-floor.v1.<X>` with the floor's move,
  and one line saying every host that writes the bucket must run X or later
  or have its writes refused, then sends one create-only PUT
  (`If-None-Match: *`) with an informational body (machine, release) the
  gate never reads. A 412 means a concurrent raise to the same X landed,
  which counts as success; a 501 falls back to a plain PUT, which can only
  move LastModified later and so only lengthens replace's wait. It prints
  the new floor, `raised_at` and `effective_at`.
- **`lower <X.Y.Z> [--yes]`** is the one floor exemption in `classify`,
  because it has to work from a host a mistaken key has locked out. It PUTs
  `koto-floor.v1.<X>` if absent, then DELETEs every valid key above X and
  every malformed `v1.` key, in that order, so the floor never drops below
  X partway. It refuses to touch another format's keys. Before the prompt it
  says what it gives up: builds from X up to the old floor may write again,
  other hosts may refuse for up to 300 seconds more, and anything that
  relied on the higher floor, such as a replace seal, may be misread by the
  builds it lets back in. It lists again at the end and prints the floor
  that resulted, since a concurrent raise can survive it.

The verbs write only through a narrow handle the gated bucket gives out,
`floor_records()`, which accepts only keys under `koto-floor.`, keeps the
read-only and offline refusals and skips only the floor check. The bypass
reaches nothing else.

A floor is in effect at `effective_at = LastModified + FLOOR_WINDOW +
FLOOR_MARGIN`, eight minutes after the raise. `FLOOR_MARGIN` is 180 seconds,
defined as twice the request timeout plus 60, so it moves with the timeout:
about 121 seconds for a write that passed its check as its window closed and
is still in flight through its one retry, and a minute of slack for listing
lag and frontend clock differences. Hosts measure their window as elapsed
time from `read_at`, and replace compares only bucket times, so a host's
offset from the bucket needs no margin.

The one piece of replace this design builds is the helper replace calls,
`floor_effect(bucket, required)` in `src/session/floor.rs`. It lists
`koto-floor.` live, GETs the winning key for the bucket's `Date`, and
answers `InEffect`, `Pending` (with the wait, on the bucket's clock), or one
of `Missing`, `TooLow`, `Unreadable` and `NoAnswer`. Replace keeps its own
compiled `required`, the reader release its Decision 6 names, maps the
first three refusals to `replace_floor_unmet` (exit 2) and `NoAnswer` to
exit 3, and decides itself whether to wait out `Pending`, which is never a
pass. Its one call per run should be the last read before the seal, so a
floor lowered during the run stops the seal. `show` calls the same helper,
so an operator and replace can't disagree.

An operator raises, after confirming every host that should keep writing
runs the named release, typically once a release that needs the floor is
out. No client raises the floor as a side effect, and no other verb writes
`koto-floor.` keys.

#### Alternatives Considered

- **`show` and `raise` only, lowering by hand.** Rejected because recovery
  from a lock-out would happen outside koto's plan-and-confirm flow, need
  the reserved key names typed exactly, and lose the PUT-before-DELETE
  order. A manual delete stays the documented way to remove the floor
  entirely.
- **A strict raise that refuses X at or below the floor.** Rejected because
  what the operator asked for already holds, and a scripted rollout would
  fail on its second run.
- **Judging "in effect" by the host clock with a skew margin.** Rejected
  because no margin bounds an unknown host offset, while the bucket's `Date`
  costs one GET of an empty object.
- **A margin of 0, 60 or 300 seconds.** Zero and 60 are shorter than the
  121 seconds a checked write can still be in flight; 300 only lengthens
  replace's wait.
- **Setting the floor through `koto session index declare --floor` or
  `koto config`.** Rejected because it ties the floor to an unrelated record
  and hides a bucket-wide raise inside a command run for another reason.
- **Making `koto session index declare` refuse below a floor now.** Left as
  a follow-up: it changes an existing command on every bucket and needs the
  first index-maintaining release pinned. `floor_effect` already serves it,
  with that release as `required`.

## Decision Outcome

A bucket's floor is the highest of its `koto-floor.v1.<X.Y.Z>` root keys
(Decision 1). An operator moves it with `koto session floor raise` or
`lower`, and `show` says what it is and whether it's in effect (Decision 3).
Every floor-aware koto process that would write the bucket reads the floor
first, from its host memo while that's younger than 300 seconds and with one
listing otherwise, and refuses with `version_floor_unmet` before its first
write when it's below (Decision 2). The CLI pre-check makes that refusal
come before any local append, gate or action; the gated bucket type makes
sure no bucket write, wherever it's sent from, goes out unchecked.

The parts lean on each other. Because raises only add keys, a raise is one
create-only PUT with no compare-and-swap, and its LastModified is a raise
time on the bucket's clock that replace can wait from. Because every
floor-aware host trusts a floor answer for at most 300 seconds, replace can
compute when a raise binds everyone: eight minutes after it, with the
in-flight write and a minute of slack. Because the memo holds the floor and
not a verdict, an upgraded host passes at once, and a warm tick sends no new
request, so the pinned nine stays nine.

Against the four things replace asks for:

1. A floor-aware build below the floor is refused before its first write,
   the unconditional context PUTs and create-only decision PUTs included,
   because those go through the gated type.
2. The refusal rides the host memo, not a request, on a warm tick. It
   can't ride a read the tick already sends, since none is bucket-wide; a
   cold host pays one listing, and a busy one at most twelve an hour.
3. `floor_effect` tells replace when a floor is in effect in the store.
4. Replace calls `floor_effect` once per run with its own required release
   and refuses `replace_floor_unmet` on `Missing`, `TooLow` or
   `Unreadable`.

What no option removes: a build older than the release that ships this
check reads no floor and is never refused. The floor binds only hosts that
upgraded to a floor-aware build. For replace that means the floor-aware
release has to reach every host before the first seal, and the operator's
confirmation before a raise is the last time anyone has to check each
host's version by hand.

## Solution Architecture

### Overview

The floor is a set of empty root keys. A floor-aware process that's about
to write the bucket asks a per-process floor answer, filled from the host
memo or one listing, and either refuses at the CLI before it does anything
or goes on. Every bucket write it then sends passes through one gated type
that asks the same answer again, and lists afresh if the answer has aged
past the window. Three operator verbs move and show the floor, and one
helper tells replace when a floor binds every floor-aware host.

### Components

```
src/session/floor.rs       Release parse and compare, key parse,
                           FLOOR_WINDOW, FLOOR_MARGIN, the memo
                           (cloud-floor.json), FloorAnswer, FloorGuard
                           (the per-process answer), floor_effect
src/session/gated.rs       GatedBucket: wraps s3::Bucket and holds a
                           FloorGuard; reads pass through, get_with_date
                           returns the Date header; every write checks
                           read-only, offline and the floor;
                           floor_records() for koto-floor. keys only
src/cli/store_guard.rs     classify() gains the floor exemptions
                           (session floor lower, host-local-only verbs)
src/cli/mod.rs             run_command: refuse_if_below_floor beside
                           refuse_if_store_mismatch; report_failure prints
                           version_floor_unmet from any error chain
src/cli/session_floor.rs   koto session floor show | raise | lower
docs/reference/error-codes.md   version_floor_unmet, floor_above_build
```

`create_bucket` returns `GatedBucket`, and every holder of a raw
`s3::Bucket` takes it instead: `CloudBackend` and `with_parts`,
`src/session/sync.rs`, `src/session/cloud_continues.rs`, the fleet module,
`src/cli/session_index.rs` and the aimed backfill. `refuse_if_read_only`
and `refuse_if_offline` move into the gated type's write methods.

### Key Interfaces

```rust
// src/session/floor.rs
pub const FLOOR_PREFIX: &str = "koto-floor.";
pub const FLOOR_WINDOW: Duration = Duration::from_secs(300);
pub const FLOOR_MARGIN: Duration = REQUEST_TIMEOUT * 2 + Duration::from_secs(60);

pub struct Release { major: u64, minor: u64, patch: u64 }
pub struct Running { release: Release, before: bool } // before: bare X.Y.Z-dev
impl Release {
    pub fn parse(s: &str) -> Option<Release>;        // "X.Y.Z" only
}
impl Running {
    pub fn current() -> Option<Running>;             // from KOTO_VERSION
    pub fn meets(running: Option<&Running>, floor: &Release) -> bool;
}

pub enum FloorAnswer {
    None,                                  // no keys
    Floor { floor: Release, key: String, raised_at: SystemTime },
    Unreadable { key: String },            // fails closed
    Denied,                                // 401/403: credentials_rejected
    NoAnswer,                              // withhold every bucket write
}

/// One per (endpoint, bucket) per process, shared by the pre-check and
/// every GatedBucket built for that bucket, so they read one answer.
pub struct FloorGuard {
    endpoint: String, bucket: String,
    memo: PathBuf,                         // <journal root>/cloud-floor.json
    window: Duration,                      // FLOOR_WINDOW, or a lower setting
    held: Mutex<Option<(FloorAnswer, Instant)>>,
}
impl FloorGuard {
    pub fn for_bucket(config: &CloudConfig, journal_root: &Path) -> Arc<FloorGuard>;
    /// Memo if young enough, else one listing through `list`; re-lists when
    /// the held answer is older than the window.
    pub fn answer(&self, list: impl FnOnce() -> ListResult) -> &FloorAnswer;
    pub fn check_write(&self, list: impl FnOnce() -> ListResult) -> Result<(), FloorRefusal>;
}

pub fn floor_effect(bucket: &GatedBucket, required: &Release)
    -> Result<FloorEffect, FloorUnmet>;
pub enum FloorEffect {
    InEffect { floor: Release, raised_at: SystemTime, effective_at: SystemTime },
    Pending  { floor: Release, effective_at: SystemTime, wait: Duration },
}
pub enum FloorUnmet { Missing, TooLow { floor: Release, required: Release },
                      Unreadable { key: String }, NoAnswer(anyhow::Error) }
```

`FloorGuard::for_bucket` returns the same `Arc` for the same endpoint and
bucket from a process-wide map, as the probe answers are kept today. The
pre-check builds the guard and a `GatedBucket` from the resolved
configuration (no request), asks `answer`, and refuses or goes on; the
`GatedBucket` that `build_backend` later builds for the same bucket holds
the same guard, so the tick's writes reuse that answer without a request.
`GatedBucket` holds its guard and calls `check_write` at the top of every
write method, with its own raw bucket's listing as `list`.

`GatedBucket::get_with_date(key)` returns the body and the response's
`Date` header (rust-s3's `ResponseData::headers`); `floor_effect` and
`show` use it on the winning key to learn the bucket's "now". It's a read,
so it passes through the gate.

`Running::current()` reads `KOTO_VERSION` in the two shapes `build.rs`
gives it. `X.Y.Z` (an exact tag) and `X.Y.Z-dev+<hash>` (commits after tag
X.Y.Z) both read as X.Y.Z. A bare `X.Y.Z-dev`, Cargo's version between
releases when no tag is visible, reads as just below X.Y.Z: it meets any
floor under X.Y.Z and not X.Y.Z itself. Anything else, `unknown` included,
reads as `None`, and `Running::meets(None, _)` is false.

The memo is `cloud-floor.json` in the koto home's journal root:

```json
{"version":1,"entries":[{"endpoint":"https://s3.example.com","bucket":"team-sessions","keys":["koto-floor.v1.0.58.0"],"read_at":"2027-01-04T10:00:00Z","highest_seen":"0.58.0"}]}
```

It's capped in bytes, written by temp-file rename and user-only, like the
name-index memo. `highest_seen` only rises; a listing whose floor is below
it prints one stderr warning naming both values (Security Considerations).

The refusal is a typed error, `VersionFloorUnmet { running, floor, bucket,
applied }`, that `report_failure` renders as the object in Decision 2.
`floor_above_build` is exit 2 from `raise` only.

### Data Flow

```
koto next s (cloud, below floor, warm memo)
  run_command ── classify: Writes(s) ── refuse_if_below_floor
     memo entry 40 s old says 0.58.0 ── running 0.57.2 ── refuse
  stdout: {"code":"version_floor_unmet","applied":false,...}  exit 3
  requests sent: 0

koto next s (cloud, meets floor, cold memo)
  refuse_if_below_floor ── LIST koto-floor. ── record memo ── pass
  build_backend ── ... the pinned nine, each write through GatedBucket
  requests sent: 1 + 9 (a warm host sends 9)

koto session floor raise 0.58.0
  parse ── running meets 0.58.0 ── LIST koto-floor. (floor 0.57.0)
  prints plan, [y/N] ── PUT koto-floor.v1.0.58.0 If-None-Match: *
  records memo ── prints raised_at, effective_at (raised_at + 8 min)

a replace run (later design)
  floor_effect(bucket, 0.58.0) ── LIST koto-floor. ── GET winning key (Date)
  InEffect → go on; Pending → wait or refuse; Missing/TooLow/Unreadable →
  replace_floor_unmet, exit 2
```

## Implementation Approach

### Phase 1: The gated bucket type

A mechanical change: `GatedBucket` replaces the raw bucket at every holder,
with `refuse_if_read_only` and `refuse_if_offline` moved into its write
methods and `get_with_date` added. No floor check yet, so behaviour is
unchanged and every existing request-count test holds as it is. It comes
first because everything after it takes `GatedBucket`, and it's the change
most likely to meet other open work in `src/session/cloud.rs`, so it lands
on its own.

Deliverables:

- `src/session/gated.rs`, and the type change across `cloud.rs`, `sync.rs`,
  `cloud_continues.rs`, the fleet and index modules

### Phase 2: The floor module

The parts no command calls yet: release parsing and comparison, key
parsing, the memo, `FloorAnswer`, `FloorGuard`, `floor_effect` and the two
constants, with unit tests for every case in Decision 1's answer list and
every comparison example, against the fake bucket.

Deliverables:

- `src/session/floor.rs` and its tests

### Phase 3: The check and the refusal

The pre-check in `run_command`, the classification exemptions, the floor
check in the gated type's writes with its re-check past the window, the
typed refusal and its rendering. Tests against the fake bucket:

- the pinned nine-request tick is unchanged on a warm host
- a cold host sends one listing before its first write, and none before a
  read-only verb
- a build below the floor sends no write request and changes no local file
- `--offline` reads only the memo
- an unreachable floor read ends `push_owed`, exit 3, with nothing sent
- an unreadable key, a truncated page and a 403 fail closed
- a listing below the memo's `highest_seen` warns once
- the local backend sends no request

Deliverables:

- `src/cli/mod.rs`, `src/cli/store_guard.rs`, `src/session/gated.rs`
- `docs/reference/error-codes.md` (`version_floor_unmet`)
- the koto-user skill's error table gains `version_floor_unmet`: don't
  retry, tell the user the host's koto needs upgrading

### Phase 4: The operator verbs

`koto session floor show|raise|lower`, with tests for each guard (malformed
version, `floor_above_build`, already met, unreadable key, the 412 and 501
answers, lower's PUT-before-DELETE order and its exemption, and `show` and
`lower` on a prefix flooded past one page).

Deliverables:

- `src/cli/session_floor.rs`, its clap wiring
- `docs/reference/error-codes.md` (`floor_above_build`), the command
  reference, and the koto-user skill's command reference

Phases 3 and 4 can ship in one release; nothing in this design raises a
floor on any bucket. Raising one is an operator step after that release is
on every host that should keep writing.

## Security Considerations

The floor is a guard against honest, outdated writers. It isn't an access
control: a patched client can skip it, and so can anyone who writes the
bucket with another tool. What follows is about keeping it from failing
open by accident, and from being lowered or flooded by anyone who can't
already rewrite sessions.

**Bucket text.** The floor comes from key names, which anyone who can write
the `koto-floor.` prefix controls. Keys parse only as `koto-floor.v1.` and
three bounded decimal parts with no leading zeros. Anything else fails
closed and is named through the escaped, capped printer the index commands
already use (`index_audit::shown`). The gate never reads a key's body.

**Flooding.** The write path reads one page with a fixed key limit, and a
truncated page fails closed, so planting more keys than a page holds stops
every floor-aware writer. The operator verbs don't stop there: `show`,
`raise` and `lower` page through the whole prefix, so `show` lists every
key and `lower` removes every valid key above its target and every
malformed one, however many were planted. Recovery from a flood is one
`lower`, from any host.

**Permissions.** Writers need ListBucket on the `koto-floor.` prefix, which
is new for credentials that stop at a workspace prefix, and `show` and
replace's helper also need GetObject on it. `raise` and `lower` need
PutObject and DeleteObject there. Those two grants should belong to the
operator's credentials only, not to each host's writer credentials: a
credential that can delete floor keys but can't write sessions could
otherwise lower the floor, letting honest older builds back onto sealed
sessions, without touching a session itself. The reference docs give the
split as the recommended policy. The memo is a user-only file under the
koto home, written by temp-file rename. `lower`'s exemption is a handle
that accepts only `koto-floor.` keys and keeps the read-only and offline
refusals, so it can't become a general bypass.

**Transport and clocks.** A custom endpoint may be plain `http://`, which
koto allows for local test stores. On such an endpoint an on-path attacker
can forge an empty listing (no floor) or a `Date` header (replace thinks a
floor is in effect early). The same attacker can already rewrite any
session in transit, so the floor is no weaker than the rest of the store,
and the design accepts that rather than refusing plain endpoints. The
reference docs say a floor only means what it says over `https://`.

**What's printed.** The refusal's upgrade command is a compiled-in
constant, the README's install line, never built from bucket text, so a
bucket can't point a user at another installer. A planted high key can make
every host print it, so the koto-user skill tells agents to report
`version_floor_unmet` to the person and never run the upgrade themselves.
The refusal prints the bucket name and two versions, already in the host's
configuration, and no endpoint, credential or bucket reply. `raise` stores
the machine name and release in the key's body, as the name-index
declaration does, readable by anyone who can read the bucket.

**A lowered floor.** Deleting keys lets older floor-aware builds write
again, and seals already written are then exposed to them. `lower` is the
only koto verb that removes keys, and it says what it gives up and asks
first. Replace reads the floor live, and should make that read the last
one before its seal, treating `Pending` as "not yet", never as success; a
lowered floor then stops new seals at once. Each host's memo also keeps the
highest floor it has seen for the bucket, and a fresh listing below that
prints one warning on stderr naming both values, so a deleted floor doesn't
go unnoticed on every host. Operators who want a record can turn on bucket
versioning and access logging for the prefix. Object lock is the wrong
tool: a retention lock on a mistaken high key would make it undeletable,
and `lower` couldn't clear it.

**Residual risk.** The floor isn't signed, so anyone holding the operator
grant, or tooling outside koto, can still lower it quietly; the warning
says so after the fact, not before. Closing that would mean signing the
floor, and nothing else in the bucket is signed either. Builds older than
the floor-aware release are never refused at all, and `raise` can't see
which release each host runs, so the operator's check before the first
raise is still a check by hand. Recording each writer's release in the
bucket, so `raise` can warn about hosts it has seen write with an older
one, is a possible follow-up.

## Consequences

### Positive

- **A floor-aware build below the floor sends nothing to the bucket.** When
  its pre-check sees the floor, from the memo or one listing, it also
  appends nothing locally and runs no gate or action; it says which version
  it is, which version the bucket wants and how to upgrade. Only the
  backstop (a floor that rose mid-command) can leave a local append, which
  stays on the host for an upgraded build to push.
- **The tick costs what it cost.** A warm host sends the pinned nine; a cold
  host sends one listing more, once per window.
- **Replace's floor dependency is one call,** answered on the bucket's
  clock, and `koto session floor show` gives an operator the same answer.
- **Every bucket write goes through one type.** The read-only, offline and
  floor refusals live in one place, and a new write site can't skip them.
- **A mistake is reversible from the host it locked out.** `lower` is
  exempt from the floor it lowers.
- **Room for a format change.** A `koto-floor.v2.` key stops every v1
  build without any migration machinery built now.

### Negative

- **Builds older than the floor-aware release are never refused.** The
  floor is only as strong as the hosts that have taken that release.
- **A raise takes eight minutes to bind,** and replace waits that long after
  each one.
- **Hosts whose credentials stop at their workspace prefix stop pushing**
  on upgrade until they're granted ListBucket on `koto-floor.`.
- **A bad high key or one this build can't parse locks out every
  floor-aware writer** until someone lowers or deletes it.
- **The gated type touches about fifty call sites** across the cloud
  backend, the file most other open koto work also touches.
- **A backward host clock step mid-window** extends that host's trust in a
  stale floor by the size of the step, and no margin covers it.
- **`raise` can't confirm that every host runs the version it names.** A
  missed host is refused loudly, not silently, but it is refused.

### Mitigations

- **Ship the floor-aware release early,** well ahead of anything replace
  seals, and confirm each host's version once, before the first raise.
- **The wait is once per raise,** about once a release, and `show` prints
  `effective_at` so nobody guesses.
- **The release notes name the grant,** and the refusal names it too.
- **The refusal names the key,** `show` lists unreadable keys, and `lower`
  removes them; `raise` refuses versions its own build doesn't meet, so a
  mistaken raise is limited to a real release some host hasn't reached.
- **The type change lands on its own, with no behaviour change** (Phase 2),
  so it can be rebased or reviewed apart from the check. The other open
  koto work in the cloud backend (the pending-scope feature that owns
  koto#889 and koto#1023, the authority work and the test-stability work)
  isn't changed by this design; whichever lands second rebases.
- **The reference docs say a host's clock must not step backwards** while
  it writes a floored bucket, as they'd say for any lease-like bound.
- **`raise` prints what it demands** before its prompt, and the refused
  host can still read everything.
- **Gating `koto session index declare` on the floor** is a follow-up that
  needs only `floor_effect` with the first index-maintaining release.
