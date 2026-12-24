---
schema: design/v1
status: Current
problem: |
  The merged design `docs/designs/DESIGN-session-needed-cost.md` settles a
  path index so `koto session needed PATH` stops scanning the whole store, but
  it leaves seven implementation points open and leaves the cloud backend's
  bucket walk untouched. That walk runs once per running session under PATH,
  serially, about 0.25 seconds of network wait each, so an instance with more
  than about six running sessions misses two seconds with a perfect index.
  The workspace removal gate's ten-second timeout also needs stating against
  koto's measured time.
decision: |
  Build the merged design as written and close its open points as follows. The
  refresh clock is the lock file's mtime, set by the refresh itself when it
  claims its slot. Filesystem types are matched by name on macOS and by
  `statfs` magic on Linux, checked once per device, so a device off the list
  makes its sessions candidates instead of sending the call to the fallback.
  Test switches sit behind `debug_assertions`. The id-to-name map takes ids
  from fresh headers for every candidate. One shared function tests anchors on
  both routes. The refresh vouches again for a session whose facts follow its
  newest witness. The bucket walks of the running sessions under PATH run on
  at most 8 scoped threads, their results folded in name order. The gate
  timeout stays at ten seconds: the index route's worst measured time is at
  most a third of it and the exact fallback's at most two thirds.
rationale: |
  Each open point has one answer that keeps the merged design's safety rule:
  anything the index can't vouch for is read, and anything that can't be read
  keeps the path. Walking concurrently changes only when each walk's answer
  arrives, because each walk already owns its request budget and returns one
  of three values, and the fold that decides the answer runs afterwards in the
  same sorted order as today. A fixed bound of 8 turns sixteen running
  sessions into two rounds without letting one call flood the bucket.
upstream: docs/prds/PRD-session-needed-path-index.md
---

# DESIGN: Building the session-needed path index, and walking the bucket concurrently

## Status

Current

This design builds on `docs/designs/DESIGN-session-needed-cost.md` (status
Proposed). It doesn't reopen that design's choices: the path index, its
witness, the exact fallback, the housekeeping refresh and the verbs are as it
settles them. It amends one statement, that the bucket walk is untouched, and
closes the points its reviews left open. That design carries a pointer to this
one.

## Context and Problem Statement

`koto session needed PATH` is a workspace manager's removal gate. The merged
design takes the local read from O(store) to O(sessions under PATH) with
`.path-index.jsonl`. Two things remain before it can be built to the
acceptance in `docs/prds/PRD-session-needed-path-index.md`.

First, seven points that reviews of the merged design raised and the document
doesn't answer: the refresh's clock, how filesystem types are matched, Btrfs
subvolumes, test switches in release builds, a stale id-to-name map after a
header rewrite, the anchor test the fast path uses, and a session with a fact
row after its newest witness.

Second, the cloud backend. `needed()` in `src/session/needed.rs` visits the
sessions in name order and, for each running session under PATH that the
local lineage doesn't release, calls `bucket::walk` in
`src/session/needed/bucket.rs`, which lists the session's prefix in the bucket
and reads its successors, one blocking request after another. The walks are
serial across sessions. Measured on a macOS host (APFS, load 15 to 20, cloud
backend, a real store of 809 sessions, read-only): over 61 real instance
paths a call takes a median 0.25 s and at most 1.29 s today. `needed $HOME`
(45 sessions under it) took 11.1 s against 0.56 to 0.95 s with a local-backend
configuration over the same store, 0.7 s of it CPU. One instance with 5
sessions took 1.47 to 1.73 s against 0.21 to 0.37 s. So the wall time under
PATH is the bucket wait, about 0.25 s per running session. `--owner-ended`
doesn't skip the walk: an unchecked walk is how that flag still answers
needed. The merged design's decision 7 leaves the walk alone, so with the
index alone an instance with more than about six running sessions still takes
more than two seconds.

The gate that calls `needed` times out at ten seconds
(tsukumogami/dot-niwa#87 saw a call take 10.45 s on a loaded host before any
of this work).

## Decision Drivers

- A path never turns from needed to not-needed because of an index, a
  thread or a timeout: doubt keeps the path.
- Answers, lines and exit codes stay byte-identical to today's.
- Under two seconds per call at 9,500 sessions, local or cloud, for up to
  sixteen running sessions under PATH, with a trusted index. A cold or
  untrusted index takes the exact fallback, which the merged design measures at
  2.11 s loaded, and says so on stderr.
- A call must not flood the bucket on a loaded host, and issues no more
  requests than today.
- Release builds carry no switch that can force the trusting branch.
- The index reads lineage no more than `needed` does, so the effort that
  removes lineage finds a short list of places.

## Considered Options

### Decision 1: Which step sets the lock file's mtime that clocks the refresh

The refresh runs from `koto next` housekeeping at most every ten minutes,
using `.path-index.lock`'s mtime as its clock. Opening a file with create
doesn't change its mtime, and writers and `needed` open it only to take
shared locks, so something has to set it.

#### Chosen: the refresh sets it when it claims its slot

A `koto next` that finds the index present takes the lock exclusively with a
non-blocking try, reads the mtime, and returns if it is under ten minutes
old. Otherwise it sets the mtime to now (`File::set_modified`) and, still
holding the lock, downgrades it to shared with `flock` (no gap in which a
rebuild could slip in), then refreshes as the merged design says. Claiming first
means two ticks racing on the same expired clock refresh once. A refresh that
fails after the claim waits for the next window, which is the cost of a bound
that already allows ten minutes of drift. A rebuild also sets it when it
ends. A missing index ignores the clock and rebuilds at once, as the merged
design says.

#### Alternatives Considered

**A timestamp row in the index.** Reading the clock then costs a parse on
every tick instead of one stat. Rejected: the point of the clock is a one-stat
common case.

**Setting the mtime at the end of the refresh.** Two ticks racing on an
expired clock both refresh. Rejected: the sweep is the cost the clock exists
to avoid.

### Decision 2: How filesystem types are matched, and what a Btrfs subvolume does

The fast path trusts ctime only on filesystems that keep it in the kernel:
APFS, HFS+, ext4, XFS, Btrfs. The merged design doesn't say how a type is
identified, and its "log on another device" rule makes a store with a
subvolume per session reread every session each call.

#### Chosen: match by name or magic, once per distinct device

On macOS `statfs` returns `f_fstypename` as a string: `apfs` and `hfs` are
trusted. On Linux it returns `f_type` as a magic number: `0xEF53` (ext2,
ext3 and ext4 share it), `0x58465342` (XFS) and `0x9123683E` (Btrfs). The shared ext magic is
accepted: ext2 and ext3 stamp ctime at least as finely as one second, and the
2-second racy margin in the merged design is longer than that, so the margin,
not the filesystem's resolution, is what guards a same-tick write. Any other
type, and any other platform, is not trusted; tmpfs, overlayfs and ZFS are on
that side. As the PRD says, an unlisted type takes the fallback.

The check runs per distinct `st_dev` among the sessions directory and the
state logs, not once for the directory: the first path seen on a device is
`fstatfs`ed and the verdict is cached by device number for the call. If any
device's type is unlisted or its `fstatfs` fails, the whole call takes the
fallback, because one untrusted log is enough to make the index unsafe for
the answer. A Btrfs subvolume per session has its own `st_dev` but the same
Btrfs type, so every subvolume passes the check, and the witness's `dev` field
records that subvolume's device. A log whose device differs from the sessions
directory's therefore isn't a candidate for that reason alone, and a store with
a subvolume per session rereads nothing it wouldn't otherwise. This replaces the
merged design's rule that a log on another device is a candidate. When device
numbers change wholesale (a reboot renumbering volumes), the witnesses mismatch
on `dev`, those sessions become candidates, and the next refresh rewrites
their witnesses.

#### Alternatives Considered

**One `statfs` of the sessions directory, as the merged design reads.**
Rejected: it misjudges every mount nested under the store.

**A runtime probe of ctime behavior.** Rejected: it can't prove a kernel's
coarse clock, only fail to observe it.

### Decision 3: Test and debug switches in release builds

Several tests need to force a `statfs` result, the sessions directory's
device, a read counter and a trust decision.

#### Chosen: `debug_assertions`, with a scan of the release binary

Each switch is read only under `#[cfg(debug_assertions)]`, as
`KOTO_TEST_ACCOUNT_HOME` already is in `src/transcript.rs`, and every name
starts `KOTO_TEST_PATH_INDEX_`. A release build compiles them out, so no
environment variable can force the trusting branch. A CI step builds a release
binary and fails if its bytes contain the prefix, which is the check that
catches a switch added outside the `cfg`.

#### Alternatives Considered

**A cargo feature for test hooks.** Rejected: integration tests build the
default debug profile, and a feature would have to be enabled by every
invocation; a forgotten feature in a release pipeline is the failure being
prevented.

### Decision 4: The id-to-name map after a header rewrite

The fast path resolves a continues row's peer id to a session name through a
map built from session rows. `rewrite_header_identity`
(`src/session/local.rs`) changes a session's name in its header, and a
relocation writes the log elsewhere, so a row's `id` or `name` can describe a
session that has since changed.

#### Chosen: ids from fresh headers for every candidate

The map is built from the rows of sessions whose witness matches. Every
candidate session's header is read in the same call, and its id and name come
from that read, replacing whatever the rows say. A header rewrite replaces the
log (`replace_log_bytes`), which moves the inode and the ctime, so the
session is a candidate and its row is not trusted. A row for a name that no
longer appears in the directory listing is ignored, as the merged design says
of removals. A test renames a session through `rewrite_header_identity` and
asserts that the old id resolves to nothing and the new one to the new name.

#### Alternatives Considered

**Resolve peer ids at refresh time and store names.** Rejected: it moves the
staleness into the stored names.

### Decision 5: The anchor test on the fast path

#### Chosen: one function, fed the raw header string

Both routes call a single `anchor_under(anchor: &str, target: &Path)` that
builds a `PathBuf` from the header's string and calls `under_dir` on it, which
is what `read_anchor` and `needed()` do today. The index stores the header's
`execution_dir` string byte for byte, not canonicalized, trimmed or lossily
converted. A unit test feeds both routes anchors with a trailing slash, `..`,
a symlinked component, a relative path and an empty string, and requires the
same boolean.

#### Alternatives Considered

**Store a canonicalized anchor.** Rejected: canonicalizing at refresh time
answers for the filesystem as it was then, not as `needed()` reads it now.

### Decision 6: A session with a fact row after its newest witness

#### Chosen: the refresh vouches again

The merged design makes such a session a candidate on every call until the
next rebuild. The refresh instead treats it like a session with no witness:
it takes an lstat, rereads the header, appends the session row, and appends a
new witness from that earlier lstat (facts before witness, under the lock, the
witness taken before the header read as in the merged design). The session stops being a
candidate after the next refresh, so the cost is bounded by the refresh
interval and not by the rebuild's.

#### Alternatives Considered

**Leave it to the rebuild.** Rejected: a rebuild runs only on an index
that is damaged, oversized or an older koto's, so the cost could last
indefinitely.

### Decision 7 (amends the merged design's decision 7): Run the bucket walks concurrently

The merged design leaves the walk untouched. With the measurement above, an
instance with more than about six running sessions misses two seconds on the
bucket wait alone, so the walk changes.

#### Chosen: at most 8 walks in flight, folded in name order

`needed()` splits into three passes. The first is today's loop over the
sorted names, unchanged except that it keeps one ordered record per session
under PATH: either a finished entry (a session that needs PATH with no walk,
including an unreadable one) or a pending slot where it would have called
`bucket::walk`, holding the session's name, its bucket prefix and id and the
lineage result `held()` produced. The second runs the pending slots on
`std::thread::scope` with at most 8 workers pulling from a shared counter, each
calling the same `walk` with its own request count and member count (so
koto#501's limits, 64 pointers, 16 members and 50 requests, stay per walk) and
storing its `Found` in its slot. The third walks the records in their original
order, filling each pending slot by today's `match (found, why)`, and builds
`needing` from them in that order. The printed line therefore names the
first-sorted session that needs the path, finished entries and walked ones
alike, however the walks finish.

A worker wraps its walk in `catch_unwind`, and threads start through
`std::thread::Builder::spawn_scoped`, so a panic or a spawn failure yields
`Unchecked` for that slot (the path is kept) and `thread::scope` never
re-panics. A read that fails or times out inside a walk is already
`Unchecked`. `Bucket::None` and `Bucket::Unavailable` skip the second pass.
`--owner-ended` is handled in the fold and doesn't change. The number of
requests is the sum over the same walks as today, since no walk is skipped or
repeated.

The reader must be `Sync` to share. `Bucket::Reads(&dyn BucketReads)` in
`needed.rs` becomes `&(dyn BucketReads + Sync)`, and `BucketReads` itself is
unchanged. `CloudBackend`'s `list` and `get` are stateless, and its
Mutex-guarded caches are `Sync`; the build proves it. A cache shared across
workers can make a walk issue a request another walk would have cached, so
the request-count test compares the concurrent run to the serial one on the
same fixture. If a type refuses `Sync`, each worker constructs its own reader
from `CloudBackend::bucket_reader`, which builds a fresh client from the same
config and costs one client setup, not a request.

The bound is the constant `MAX_CONCURRENT_WALKS = 8`. It isn't configurable,
because a configurable bound would let a configuration flood the bucket. The
worst-case wall time is `ceil(n / 8)` rounds of the slowest walk, itself
bounded by the existing per-request timeouts and the 50-request cap.

#### Alternatives Considered

**Unbounded, one thread per running session.** Rejected: a path with 45
sessions would open 45 connections at once on a host that is already loaded.

**An async client.** Rejected: the S3 client is blocking (`rust-s3` with
`sync-rustls-tls`), and an async rewrite is out of proportion to the
saving.

**Skip walks for sessions whose lineage is already released locally.**
Already true: `held()` returns `None` for those and no walk is made.

**Batch the listing of all prefixes.** Rejected: the walk lists each
session's own prefix and then follows successors, so there's no single
listing to share.

### Decision 8: The gate timeout

#### Chosen: ten seconds stays, under a two-part rule

The workspace configuration's `before_remove` timeout is ten seconds, and a
call that overruns it keeps the instance and the next pass retries, so the
timeout trades only waiting time, never safety. The rule has two parts because
`needed` has two routes with different roles. The index route is what the gate
takes in the steady state, so the timeout must be at least three times its
worst time: at most 3.33 s. The exact fallback runs only while the index is
missing or untrusted, so the timeout must be at least one and a half times its
worst time: at most 6.67 s.

The measured results below give the verdict for each figure. The index route
holds with a wide margin (worst 0.18 s at a load of about 18, 0.49 s at a load of 35 to
49, against 3.33 s). The cloud walks hold (worst instance path 1.15 s, the
45-session directory 2.26 s, against 3.33 s). The fallback holds its bar
(worst 5.75 s against 6.67 s), with less room than the others. The old
single three-times rule would have failed the fallback and moved the timeout
to 18 s, but that would make every pass wait longer on a slow host to cover a
case that is already safe. The timeout stays at ten seconds and the workspace
configuration doesn't change.

#### Alternatives Considered

**Raise the timeout to 18 s (three times the fallback's worst).** Rejected:
the fallback is the rare case, and an overrun there keeps the instance
without loss, so a longer timeout would slow every pass to cover it. It also
doesn't help a hung read.

**Raise the timeout now, without a rule.** Rejected: it hides the cost the
other decisions remove.

## Decision Outcome

**Chosen: 1 (claim the clock) + 2 (name or magic, per device) + 3
(`debug_assertions`) + 4 (fresh ids) + 5 (one anchor function) + 6 (vouch
again) + 7 (8 concurrent walks) + 8 (ten seconds stays, two-part rule).**

The index is built as the merged design describes, with its seven open points
closed as above. `needed` answers from the index when it is trusted and from
the exact scan when it isn't, printing one stderr line either way a cold or
untrusted index calls for. Under the cloud backend the bucket walks of the
running sessions under PATH overlap, bounded at eight, and fold in name order,
so the printed answer and exit code match the serial walk's. The lock file's
mtime is the refresh clock and the refresh sets it. The measured results and the
gate timeout statement are in this design.

## Solution Architecture

### What changes, by file

- `src/session/path_index.rs` (new): row types, the append and read of
  `.path-index.jsonl`, the witness, the staleness rule, rebuild, refresh,
  `anchor_under`, the per-device type check, and the debug switches.
- `src/session/needed.rs`: `needed()` becomes candidate source plus one
  judgment, plus the three-pass bucket handling of decision 7.
- `src/session/needed/bucket.rs`: unchanged apart from being called from
  worker threads.
- `src/session/continues_bucket.rs`: `BucketReads: Sync`.
- `src/session/links.rs`, `src/session/import_links.rs`,
  `src/session/cloud.rs`: append continues and import rows under the shared
  lock, as the merged design's writers table says.
- `src/cli/mod.rs`, `src/cli/session.rs`: the `path-index` verbs and the
  refresh hook in `handle_next`.

### Where the index and the lineage meet

The index records two lineage facts, continues rows and import rows. Those
are the only places it depends on lineage; everything else is anchors,
kinds and ids. They are written in `links::write_continues` and
`write_reserved_record`, in `import_links.rs`, and in the cloud backend's
replay of reserved keys. The fast path reads lineage from the holders' and
copies' own files, as `needed()` does through `Graph` and `held()`, and the
bucket walk reads it through `parse_relation`. The effort that removes the
continues relation touches those three writers, the two row types, `held()`
and `bucket::member`, and nothing else in the index.

### Where the index and the questions meet

A question one session raises to another keeps the other's directory while
it's open, and nothing in the addressee's own files says so. A `waits` row
does: `{"v":1,"t":"waits","raiser":...,"raiser_id":...,"decision":...,"recipient":...}`.
`needed` then reads the raiser's store to see whether the question is still
open.

- **A raise** appends its row under the shared lock when there is an index or
  a lock file, after the question itself is written. When the row can't be
  written, it touches the raiser's state log, so the raiser is read.
- **A rebuild** works every row out from the raisers' own decision records on
  this host, and copies nothing from the index it replaces. So an index built
  after a question was raised, or deleted and built again, holds the same rows
  as one that was there all along. Closed questions get a row too.
- **A refresh** does the same for each session it vouches for again, before
  the witness, and appends only the rows the index lacks. If another process
  replaced the index after the refresh read it, the refresh appends nothing:
  the new file may lack a row it would skip.
- **Records that can't be read** (an area that can't be listed, or one entry
  that can't be parsed) leave the session without a witness. It's read on
  every call, and the answer is the one the full scan gives. A rebuild still
  writes rows for the questions it could read; a refresh writes none.
- **An answer** is kept by the session that gave it. After a question was
  passed on, that may be a session neither the raiser nor the addressee leads
  to, so the closure also takes every session with a `koto/aimed/<raiser id>/`
  directory for a raiser whose question names, or came from, a candidate, or
  came from a session a candidate's run continues. Those last two are read from
  the sessions' records and not from the rows, since a session without a witness
  may have questions and no rows.

A raise during a rebuild isn't lost. The question is on disk before the raise
looks for the index. A rebuild that starts later reads it. One already running
holds the lock: the raise waits up to two seconds and appends its row to the
new index, or gives up and touches the raiser's log, which no longer matches
the witness the rebuild took.

**Cost.** A rebuild opens every decision record in the store, on at most eight
threads, and `koto next` pays for it when the index is missing or came from an
older koto. Medians on a store of 9,500 sessions holding 65,360 decision
records, on ext4 with everything in the page cache, 32 cores and a load average
near 13:

| Command | Before | After |
|---------|--------|-------|
| `koto session path-index rebuild` | 0.54 s | 0.36 s |
| `koto next`, refresh due | 1.54 s | 1.53 s |
| `koto next`, no index | 1.94 s | 1.74 s |
| `koto next`, an older koto's index | | 1.83 s |
| `koto session needed` from the index | 0.07 s | 0.16 s |

`needed` costs more because the index now holds a row per question, and because
the search for answers lists `koto/aimed` in every session. Held to one core,
the rebuild takes 1.74 s and the `koto next` that meets an older index 3.01 s;
on four cores, 0.50 s and 1.92 s. A cold page cache wasn't measured.

**Older kotos.** A rebuild from before this section copied the question rows
from the index it replaced and never read the questions, so a row that was
never written stayed lost. Its witnesses say nothing about questions. A witness
written now carries `"waits": true`, and one without it counts as no witness:
the session is read on every call until a refresh vouches for it. When an index
holds only unmarked witnesses, the next refresh of `koto next` rebuilds it
instead. Until then `needed` reads every session, which takes about as long as a
full scan.

The mark is a field because of how an older koto reads the file. It skips a
field it doesn't know, but refuses the whole index over an unknown row type or
format version, and the index it then rebuilds has none of the question rows.
With the mark on the witness it reads the new index, copies the rows forward
when it rebuilds, and writes its own witnesses without the mark, so a mark is
never carried onto a session whose questions weren't read. An older koto
doesn't rebuild a newer one's index for being newer. A newer koto rebuilds an
older one's once, at the first refresh that finds no witness it can count.

An older koto still trusts any index it can read, so it answers "not needed" for
the addressee of a question whose row the index lacks. That happens when:

- the question was raised while there was no index, or the index was deleted
  since, and an older koto built the one in use;
- the row was never written, and an older koto's refresh vouched for the raiser
  again;
- an older koto took the question over with `koto decisions inherit`, which
  wrote no row.

A rebuild by a newer koto restores all of these rows. Until every koto on a
machine is updated, the older one can miss such a question.

**Taking a question over.** `koto decisions inherit` raises the question again in
the session that takes it over, so it records a row as a raise does. Without it,
the addressee's directory read as not needed once the child's session was gone.
Repeating a finished `inherit` records the row again. A raise that is killed
after its question is written and before its row is has no such repeat: its row
comes back with the next rebuild, or with a refresh once the raiser's state log
has changed.

### Measurement harness

`tests/needed_store_probe.rs`, ignored by default like
`tests/big_store_probe.rs`, builds a store of 9,500 or more sessions in a
scratch directory through `KOTO_SESSIONS_BASE` and `KOTO_HOME` from a fixed
seed, with a mix of terminal, cancelled and running sessions, anchors under
a few hundred instance directories and some lineage links, and times
`koto session needed` over twenty or more paths, with and without the index,
recording the load average. The cloud case runs the existing fake S3
(`tests/support/fake_s3.rs`) with a per-reply latency for the concurrency
test, and a read-only run against a real cloud-backend instance with more
than six running sessions supplies the before and after figures in the
measured results below.

### Measured results

All figures are from one macOS host on APFS, taken under load; each states its
load average and session count. No figure here depends on the host's name.

- Generated store, 9,600 sessions (813 real session logs replicated eleven
  times), 61 to 66 instance paths, 20 or more paths timed per run. Before the
  index (koto 0.55.0): median 3.01 s, worst 9.29 s, load about 20. Index
  route: median 0.09 s, worst 0.18 s, no notice, load about 18; the index
  rebuild took 12.65 s. Exact fallback with the index removed: median 3.24 s,
  worst 5.75 s, load about 20.5. Answers were equal path by path across the
  three runs.
- The probe on 9,500 generated sessions, 24 paths, load 35 to 49: index route
  worst 0.49 s, fallback worst 5.19 s, rebuild 2.9 s, answers equal.
- Cloud walks on the fake S3, 12 running sessions at 100 ms per reply, 30
  requests: 0.64 s concurrent against 3 s one after another.
- A cloud-backend instance store of 836 sessions with no index (so the
  fallback scan plus the walks), 66 instance paths plus one directory holding
  45 sessions, load about 20. Before: median 0.29 s, worst instance path
  1.41 s, the 45-session directory 11.50 s. After: median 0.31 s, worst
  instance path 1.15 s, the 45-session directory 2.26 s.

Against the rule in decision 8: the index route (0.18 s, 0.49 s loaded) and the
cloud walks (1.15 s, 2.26 s) are under the 3.33 s bar; the fallback (5.75 s)
is under the 6.67 s bar. The gate's `[session.before_remove]` `timeout = "10s"`
stays.

### Test plan

Acceptance in the PRD is implemented as: an oracle test that runs today's
graph scan, the index route and the fallback over one fixture store and
compares answer, line and exit code; a stale-witness table for each kind of
write the PRD lists; corruption cases for the fallback; a read counter
(`KOTO_TEST_PATH_INDEX_READS`, debug only); a fake reader with a sleep and a
peak counter for concurrency; and a fixture where the first-sorted walk
finishes last.

## Implementation Approach

One pull request, in this order, each step buildable; the oracle tests that
compare the routes arrive with step 2, where there are two routes to compare:

1. The index file, its writers, rebuild, refresh with the claimed clock,
   vouch-again, and `path-index rebuild`.
2. `needed` reads the index: the candidate source, the per-device type check,
   `anchor_under`, the id map, the stderr notice and the oracle tests.
3. `path-index status`, text and `--json`.
4. Concurrent walks and their tests.
5. The measurement probe, its results, the design edits and the gate timeout
   statement, the skill and CLI guide updates.

## Security Considerations

The risk that matters is a wrong "not needed": the gate then lets a workspace
be removed while a live session still sits under it. Every control below
serves that one outcome.

**Forged or damaged index.** The index sits in the sessions directory with the
store's own permissions and holds paths and ids already in the state logs; an
attacker who can write it can already write the logs. Damage is the likelier
case. A missing file, an unknown version, an unparseable line, an unknown row
type and a torn final line all send the call to the exact fallback. A listed
session with no row, or a row whose witness doesn't match its lstat, is a
candidate and its header is read. Duplicate or colliding ids (a copied
session, an import) make the id-to-name map answer "unresolved" for that id,
which keeps the path.

**Stale witnesses.** A witness is taken from an lstat made before the header
read and written only when the ctime is 2 seconds old, in the refresh and the
rebuild alike, including the vouch-again step of decision 6. The ctime trust
rests on the filesystem list in decision 2. It doesn't survive a snapshot
rollback or a clock step on a filesystem the list trusts; those residual cases
make a witness match a log that changed. They are named here as accepted risk:
the same rollback would also undo the removal gate's own state, and the
rebuild verb repairs it.

**Debug switches.** Switches that force trust or fake a `statfs` result exist
only under `debug_assertions` and carry the `KOTO_TEST_PATH_INDEX_` prefix.
Nothing forces trust from the environment: the switches fake inputs (a
filesystem type, a device number, a read counter), never the verdict, and none
turns a candidate into a non-candidate. CI builds the release profile, fails
if the binary holds the prefix, and fails if the release profile enables debug
assertions. A custom or debug build run against a real store is a residual risk
that the missing verdict switch bounds.

**Lock file.** `.path-index.lock` is created with the store's file mode and
opened without following a symlink. A reader takes its shared lock with a
try-lock loop bounded by the log-lock wait, and a call that can't get it falls
back instead of blocking the gate. An mtime in the future counts as an expired
refresh clock, so a bad clock can't switch the refresh off.

**Concurrent walks.** Walks read the bucket and write nothing there. They share
one reader and its credentials; the per-worker fallback in decision 7 builds a
client from the same configuration, so no credential is copied beyond what a
client already holds. The 8-connection bound and the per-walk limits cap the
load. A worker's panic is caught and becomes `Unchecked`; a build with
`panic = "abort"` would end the process instead, with an exit that isn't 0 or 1 (koto's own
exit code 2 is already the "can't tell" answer, and the pull request states
how the gate reads it). A poisoned
cache lock is handled the same way, as `Unchecked`. Today's loop also walks
every running session (it has no early exit), so the request count is
unchanged. The bucket's contents are as trusted as they are today: lineage
read there decides only whether a successor releases PATH, and an unreadable
member leaves the path needed.

**Gate timeout.** The pull request measures the worst combined case, an
untrusted index plus more than six walks, against the 3.33 s bar of decision 8
and checks and states how the gate treats a timeout or a crash, because "doubt
keeps the path" holds only if a timed-out call isn't read as not-needed. That
check reads the gate's configuration and doesn't change it.

## Consequences

### Positive

- Under two seconds per call at 9,500 sessions on either backend for up to
  sixteen running sessions.
- The merged design's open points have one answer each, with a test.
- The bucket wait overlaps without changing a request or an answer.

### Negative

- A cold index costs one exact scan per call until built.
- A path with more than sixteen running sessions takes more rounds.
- The index adds a file and a lock to the store.

### Mitigations

- The first `koto next` after an upgrade builds the index.
- `path-index status` and the stderr line name the cause and the fix.
- The bound of 8 is a constant that one change can raise if a measurement
  shows room.
