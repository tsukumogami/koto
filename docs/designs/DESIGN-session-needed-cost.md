---
schema: design/v1
status: Proposed
problem: |
  `koto session needed PATH` is the removal gate a workspace manager runs
  before it deletes an instance or a worktree, once per candidate. Every call
  reads the whole local sessions directory twice, whatever PATH is: the
  hierarchy graph's scan over every session, then a second pass over every
  header. At about 9,600 sessions a call retires about 22 billion
  instructions and takes 1.65 to 6.55 seconds on a loaded host, so niwa's
  30-second step budget answers only a few candidates per reap pass and
  keeps the rest because time ran out. The cost grows with the store, not
  with the path asked about.
decision: |
  koto keeps a path index in the sessions directory, `.path-index.jsonl`:
  append-only rows mapping each session to its header's execution_dir, kind
  and id, the continues links and imported copies the lineage check
  follows, and a witness of each state log's device, inode, birth time,
  ctime and size, taken by an lstat before the header read the row vouches
  for. Only a full rebuild and a housekeeping refresh at `koto next`
  startup write session and witness rows, each session's facts before its
  witness; writers append continues and import rows before they write.
  `needed` lists the store, lstats each state log, and reads the real
  header of every session with no witness, with any field different from
  its newest witness, with a fact row after that witness, or whose log
  sits on another device, plus those the index places under PATH. A
  missing or damaged index, a header that doesn't parse, a session entry
  that isn't a real directory, or a store on a filesystem type outside a
  short list of local ones sends it to an exact header-only scan with one
  stderr line saying why. Answers don't change. niwa gains an optional
  once-per-pass `preflight` command and dot-niwa moves its `--help` probe
  into it; niwa's per-path contract and budgets stay.
rationale: |
  Only an index takes header reads off the per-call cost: a narrower scan
  still opens every header (2.11 seconds on a loaded development host,
  which misses the requirement on its own), and batching in niwa changes
  niwa's engine-neutral contract and still costs one full scan per pass.
  The ctime witness makes the index safe against every writer without a
  list of which release wrote how: any write to a state log, in place or
  by rename, moves its ctime, and userland can't set ctime back, so every
  session written since the last refresh is re-read. On that host one
  lstat per state log measured 0.06 seconds loaded, and a call is
  estimated at 0.1 to 0.2 seconds loaded. Falling back to the exact scan
  rather than answering 2 keeps removals working while the index heals.
  The one named exception to the 2-second requirement is a cold index,
  limited to two bounded windows: until the first run after an upgrade
  builds it, and until the next housekeeping check after it's lost.
upstream: docs/briefs/BRIEF-session-needed-cost.md
motivating_context: |
  On niwa main a reap pass has 30 seconds for its mapped units and 30 for
  each gate step, and asks serially. Timed on a development host at 9,632
  sessions, no `needed` call fit twenty candidates into one step, and passes
  kept instances with "time ran out" reasons that had nothing to do with
  whether they were needed.
user_visible_surface: true
---

# DESIGN: Answering koto session needed without a store scan

## Status

Proposed

## Context and Problem Statement

`koto session needed PATH` answers whether any workflow session still needs a
directory (`docs/guides/cli-usage.md`, "session needed"). It exits 0 when
PATH isn't needed, 1 when it is, with one line of at most 200 bytes naming
the session whose name sorts first and why, and 2 when it can't decide.
niwa's removal gate is the main caller. niwa never names koto: it runs a
workspace-declared `[session.before_remove]` shell command before every
removal, reads only the exit status, keeps on anything but 0, and uses the
last non-empty output line as the keep reason (niwa
`internal/cli/removal_gate.go`). The tsukumogami workspace declares that
command as three fail-open guards followed by
`exec koto session needed "$NIWA_REMOVE_PATH"`, with a 10-second timeout
(dot-niwa `.niwa/workspace.toml`). The contract both sides follow is niwa's
`docs/designs/DESIGN-instances-outlive-sessions.md` and its plan: exit 0
removes, anything else spares, every failure spares, and the verb never
answers 0 for a store it can't list.

### What a call costs today

`needed()` (`src/session/needed.rs`) does a full scan, twice over, on every
call:

1. `Graph::scan` (`src/session/hierarchy/graph.rs`) lists the store and runs
   `SessionFacts::read` (`src/session/hierarchy/facts.rs`) for every
   session: it opens the state log and parses its header, reads and parses
   `ctx/manifest.json`, reads the pin, walks `ctx/koto/` to depth 4, opens
   every link file, and checks `ctx/chain/parent`. `find_migrated` reads
   whole logs for imported copies.
2. `needed()` then loops over every name again and opens each state log a
   second time to read `execution_dir` (`read_anchor`), because the graph's
   parsed header doesn't keep it.
3. Only sessions anchored at or under PATH get the expensive read: the whole
   log replayed by `inventory::inspect` (`src/session/inventory.rs`), and for
   running ones the lineage check `held()` and, under the cloud backend, the
   bucket walk (`src/session/needed/bucket.rs`).

The graph is used only for lineage (kind, header id, resolved continues
links, unreadable links and imported copies), and lineage matters only for
the handful of sessions under PATH. Status plays no part in the scan:
running, terminal, cancelled sessions and closed anchors cost the same.
Nothing is cached between calls, and no lock is taken.

An earlier read on a development host whose store held 9,632 session
directories (67,192 files, 3.5 GiB, 2,938 of them closed anchors), each
command run alone with the store already in memory:

| Call | Answer | real s | user s | sys s | instructions |
|------|--------|--------|--------|-------|--------------|
| `needed`, instance A | needed (4 sessions) | 6.55 | 0.33 | 1.75 | 23.6e9 |
| `needed`, instance B | needed | 1.65 | 0.29 | 1.16 | 22.4e9 |
| `needed`, instance C | not needed | 3.10 | 0.62 | 2.34 | 22.2e9 |
| `needed`, instance D | not needed | 3.79 | 0.61 | 2.89 | 22.4e9 |
| `needed`, instance E | not needed | 3.00 | 0.55 | 2.40 | 22.0e9 |
| `session list --execution-dir`, C | n/a | 1.07 | 0.12 | 0.70 | 4.8e9 |
| `needed`, instance C again | not needed | 5.91 | 0.62 | 3.05 | 22.9e9 |

Every `needed` call did the same 22 to 24 billion instructions whatever the
path or the answer, so a typical call is about 3 seconds and the spread
comes from host load, not the cache (no block input on any run; the repeat
on C was slower than the first). Most of the time is kernel time spent on
about 67,000 file opens and stats. The header-only scan behind
`koto session list --execution-dir` (`src/session/local.rs`) does about a
fifth of the work; its 1.07 seconds is a quiet figure from this earlier
read. The later figures in this document were all taken under load (Cost).

### Why that breaks the gate

niwa asks serially, one candidate at a time, with no batching or cache. Each
run gets the declared 10-second timeout; each gate step has a 30-second
budget (`defaultRemovalGateBudget`); and on niwa main, since niwa#581, the
whole mapped-reap stage has a 30-second deadline (`passDeadline`, niwa
`internal/cli/pass.go`) that also covers rule evaluation, git reads and the
removals. A candidate the budget can't reach is kept with one of three
reasons: `before_remove timed out after 10s`, `this step's 30s before_remove
time ran out before it could ask`, or `the pass's time ran out before
before_remove could ask`. Nothing is persisted, and the next pass asks again.
At 3 to 7 seconds a call, one pass answers four to ten candidates and keeps
the rest for a reason unrelated to whether they're needed. Each ask also
starts two koto processes, since the declaration probes
`koto session needed --help` before the real call.

### Goal

Every `needed` answer in under 2 seconds at today's store size or larger
(the store's 2026-11-27 size, about 9,500 sessions, is the floor), and
twenty candidate instances answered in one reap pass with no time-ran-out
keep. There's one named exception: a call made while the index is cold,
inside one of the two bounded windows that Cold start describes, costs the
exact scan instead.

The verb's answers don't change: same exit codes, same line, same meaning,
whichever koto wrote the store. The gate fails toward keeping, never toward
removing a live instance.

## Decision Drivers

- **D1. Same answers.** Exit 0, 1 and 2 and the printed line stay exactly
  as `needed()` computes them today, including its edges: a header the verb
  reads and can't parse makes the answer 2 unless another session needs
  PATH, and a PATH that can't be canonicalized is 2.
- **D2. Cost well inside the budget.** Under 2 seconds per call at today's
  size or larger is the requirement, outside the two cold-index windows
  named in Cold start. The design target is under 0.5 seconds at about
  9,600 sessions, so twenty candidates fit one 30-second step with room
  left for the pass's other work, and a cost that grows with the sessions
  under PATH rather than the store wherever that doesn't mean trusting
  writers the index can't see.
- **D3. niwa's contract stays.** One engine-neutral command per path, exit
  status only. Nothing in niwa should need to know koto has an index, and
  anything niwa gains must be engine-neutral too.
- **D4. Fail toward keeping.** Anything the index gets wrong, and anything
  a writer that doesn't know the index does, may cost time or keep an
  instance; it must never let a running session's directory be removed.
- **D5. No silent degradation.** koto#640 is an index that falls back to a
  full sweep and says nothing; koto#637 is a slow-path hint that names a
  command that doesn't help. A fallback here says so in one line and names
  the command that fixes it.
- **D6. The verb writes nothing.** `needed` is documented as read-only and
  niwa's design relies on that. It may read an index; it may not build or
  repair one.
- **D7. The cloud bucket walk keeps its reads and limits.** koto#501's walk
  runs for running sessions under PATH that the local lineage doesn't
  release, and keeps its limits. Amended by
  `docs/designs/current/DESIGN-session-needed-path-index.md`: the walks of one call
  now run concurrently, at most 8 at a time, because a measured cloud walk
  costs about 0.25 seconds per running session and an instance with more
  than about six running sessions misses two seconds on that wait alone.
- **D8. No dependency on pruning.** The store keeps growing until
  retention catches up, and store pruning is on hold for now.

## Considered Options

### Decision 1: How `needed` finds the sessions under PATH

The answer depends on three things: which ordinary sessions are anchored at
or under PATH, the lineage of the running ones (continues successors and
imported copies, wherever they're anchored), and whether any session's
header in the store can't be read. Today all three come from reading every
session. The question is what replaces that read, and which sessions it
still has to read because a writer the index can't see may have changed
them.

#### Chosen: a path index checked against a ctime-bearing witness of each state log (B)

koto keeps an append-only file in the sessions directory recording each
session's anchor, kind and id, its continues links and imported-from
records, and a witness of its state log: device, inode, birth time (when
the filesystem has one), ctime and size, taken by an lstat before the
header read the row vouches for. `needed` lists the store and lstats each
state log. A session with no witness, or whose log differs from its newest
witness in any field, is a candidate: something wrote it since the index
last looked. So are the sessions the index places under PATH. Candidates
get their real header read and are judged through the same per-session code
as today. The index supplies candidates; the files supply the answer.

The index is roughly 2 to 3 MB today, read sequentially. What scales is the
lstat sweep and the headers written since the last refresh. On a
development host whose store held 9,662 state logs, the readdir plus one
lstat per state log took 0.06 seconds under load, and a header read about
0.22 ms. The estimate is 0.1 to 0.2 seconds a call loaded, index parse and
process start included. The acceptance check below times it.

#### Alternatives considered

**A narrower scan (A).** Drop the graph build: one header read per session
to find the candidates and spot unreadable headers, then read lineage only
when a running session is under PATH, by listing each session's
`koto/links/continues/` and `koto/imported-from`. A finished instance with
no running session needs only the header pass. This is what
`session list --execution-dir` already costs: 4.8e9 instructions, 1.07
seconds quiet in the earlier read, 2.11 seconds loaded on the same host
later, and about ten seconds at ten times the store. It needs no new file
and can't go stale. Rejected as the main path because every call opens,
reads and parses every header, and at 2.11 seconds loaded it misses the
requirement on its own. It's kept as the fallback (Decision 2), where it
beats today's scan by about five times with the same answer.

**Batching in niwa (C).** niwa would collect a pass's candidates and ask
once, and koto would answer every path from one scan. One scan per pass
instead of one per candidate fixes the step budget at today's size. But it
changes niwa's gate from one engine-neutral command per path into a
multi-path protocol every engine would have to speak (D3), each pass still
pays a full scan (1.65 to 6.55 seconds today, 16 to 65 at ten times the
store, past the 30-second deadline), and a single call no longer meets a
2-second bound. A batch contract would need its own niwa design; it isn't
needed once a single call is fast.

**Trust the index without a per-session check.** That would make the fast
path O(sessions under PATH), but a pre-index koto can rebind a session into
PATH and append nothing. A trigger of "any session directory newer than the
index" doesn't help: an aware tick appends to the index and then writes into
its session directory, so it fires on every ordinary write. Rejected while
pre-index koto can write to the store.

**Refuse the fast path on a store that uses the cloud backend.** Older
releases overwrite state logs in place during pulls and reconciliation, so
refusing the index wherever the cloud backend has been used would be exact.
But nothing in the store shows whether a pre-index koto may still write to
it, so on a host that uses the cloud backend the refusal is permanent, and
the fallback alone measured 2.11 seconds loaded, missing the 2-second
requirement. Rejected.

**Index rows from aware sync-stamp writes.** Keep a device, inode and birth
time witness, and have each aware push or pull append a row, so a
cloud-touched session is re-read only when its stamp is newer than its
row. It still keys off stamps: pulls before v0.23.0 left none, and
accept-remote reconciliation of a child never pushed from this host stamps
nothing, so both stay invisible. It also keeps four lstats per session
(0.93 seconds loaded) and adds a row per push or pull. Rejected.

**An identity witness plus re-reading every cloud-touched session.** This
design's earlier draft: a device, inode and birth time witness written by
`replace_log_bytes`, and every session holding a cloud backend file read on
every call. More than half the development host's sessions hold one, so a
call came to about 2.1 seconds loaded (0.93 seconds of lstats plus about
5,400 header reads), and an in-place write keeps the identity, so a session
an older koto pulled and never pushed from this host could be re-anchored
unseen. Rejected.

### Decision 2: What `needed` answers when it can't trust the index

The index can be missing or damaged. A session entry can be a symlink,
which today's scan answers 2 for. A store on a filesystem whose ctime the
kernel doesn't keep itself (a network share, FUSE, a VM or container share)
can report stale or made-up ctimes. And a header the fast path reads
may not parse.
The verb has to answer something, and the answer must never move toward
removal (D4). A session the index has no row for isn't one of these cases:
it's a candidate, and its header is read.

#### Chosen: answer from the exact narrow scan, and say so on stderr

`needed` runs option A's header-only scan, which gives the same answer as
today at about a fifth of the cost, and prints one line to stderr before its
answer, for example:

```text
koto: the path index in this store has a line that doesn't parse, so this answer came from a full scan; run `koto session path-index rebuild` to fix it
```

The line names which check failed and the command that fixes it (D5); for a
filesystem type not on the list or a session entry that isn't a real
directory it says that instead, since a rebuild can't fix either. It's
printed before the answer because niwa takes the last non-empty line as the keep reason, so the
answer line stays the reason exactly as today. If the fallback runs past
niwa's 10-second timeout at a much larger store, niwa kills it and keeps the
instance, which is the safe direction. `needed` never writes the index
itself (D6); it's rebuilt by the verb the line names or by the next koto
housekeeping pass (Solution Architecture).

#### Alternatives considered

**Answer 2 while the index is stale.** Cheap and safe, but every removal in
the workspace stops until someone rebuilds, which turns a missing file into
an outage of the reaper. An exact answer in about 2 seconds loaded is better
than no answer. Rejected.

**Fall back to today's `Graph::scan` path.** Same answer, five times the
work of option A. Rejected; the graph path stays only as the test oracle.

### Decision 3: What changes on niwa's side

#### Chosen: a once-per-pass preflight in niwa, and dot-niwa moves its probe into it

At an estimated 0.1 to 0.2 seconds a call loaded, twenty candidates fit both
the 30-second step budget and the 30-second pass deadline, so niwa's
per-path contract and budgets stay. The `koto session needed --help` probe
stays as a guard but runs once per reap pass. niwa runs the declared command
per candidate with no state between runs, so that needs a small,
engine-neutral addition: an optional `preflight` command in
`[session.before_remove]`, run once per pass and reused for every gate in
it, into which dot-niwa moves its probe (details in the niwa section of
Solution Architecture).

#### Alternatives considered

**Drop the probe.** It saves the same process start, but a koto without the
verb would then be judged by clap's usage error instead of by an explicit
guard that says what's missing. Rejected.

**Keep the probe per candidate.** No niwa change, but every ask starts two
koto processes, doubling process starts for a check whose answer can't
change within a pass. Rejected.

**Raise niwa's step budget or pass deadline.** That would make today's slow
calls fit, but every implicit reap at create, dispatch and watch can already
spend about 90 seconds in gate runs (mapped reap, backstop, worktree sweep),
and a longer budget makes that worst case longer for every user while fixing
nothing in koto. Rejected; it can be revisited if the acceptance check shows
time-ran-out keeps with a healthy index.

## Decision Outcome

koto gains a path index, `.path-index.jsonl` in the sessions directory. Each
row is one short JSON line appended the way `_terminal_index.jsonl` appends
(`src/engine/terminal_index.rs`): `O_APPEND`, at most 4 KiB, fsync. A
session row records name, header id, kind and execution_dir; a continues row
records holder, named predecessor and recorded id; an import row records
copy, source name and source id; a witness row records a state log's device,
inode, birth time where there is one, ctime and size. Writers that link or
import append their row before the write it describes, so a crash between
the two leaves a row with no matching write, never a write with no row.
Session and witness rows come only from a full rebuild and from a refresh in
the housekeeping at `koto next` startup, at most once every ten minutes,
each witness from an lstat taken before the header read it vouches for and
only once the log's ctime is at least 2 seconds old, and each appended
after the session's fact rows under the index lock.

`needed` stays one call per path. It checks that the store's filesystem type
is on a short list of local ones, reads the index, lists the store once,
checks that each entry is a real directory, and lstats every state log. A
session with no witness, with any field different from its newest witness,
with a fact row after that witness, or whose log is on another device than
the sessions directory is a candidate, and so is any session the index
places under PATH. It reads each candidate's real
header and keeps today's per-session judgment unchanged. Anything it can't
trust sends the call to the exact header-only scan with one stderr line.

A read-only `koto session path-index status` reports what the index knows
and whether `needed` would trust it, and `koto session path-index rebuild`
rebuilds it. The housekeeping refresh also rebuilds an index that's missing,
damaged or oversized, best effort. Safety doesn't wait on it: a session the
refresh hasn't reached is a candidate and costs one header read.

On niwa's side, `[session.before_remove]` gains an optional `preflight`
command run once per reap pass, and dot-niwa moves its `--help` probe into
it. Pruning old terminal sessions isn't part of this design and isn't
needed for it.

### Rationale

The index changes what the verb reads, not what it decides. Every fact the
answer rests on comes from the session's own files; the only thing taken on
the index's word is that a session it places elsewhere, whose state log
still matches its witness in all five fields, isn't anchored under PATH.
That holds because the witness was taken before the header read it vouches
for, and nothing short of root can write the log without moving its ctime.
The listing catches sessions the index never saw, and a fallback that
announces itself covers the rest. The cost accepted is a second record of
each anchor, a refresh that appends rows for every session written since
the previous one, and an lstat per session that keeps the call growing with
the store, slowly.

## Solution Architecture

### Overview

```text
writers (link --continues, import, pull replaying reserved keys)
   |  1. append continues/import row to <sessions>/.path-index.jsonl (shared lock)
   |  2. write the link / imported-from                              (as today)
   v
housekeeping at koto next startup (<= once per 10 min), path-index rebuild
   |  lstat each state log -> re-read headers with no or mismatched witness
   |  -> append session row, then its witness if ctime is >= 2 s old
   v
koto session needed PATH
   canonicalize PATH -> statfs -> read index -> list store (d_type) -> lstat logs
        | trusted                          | fs type not on the list,
        v                                  | missing/damaged index,
   candidates: no witness, any field       | non-directory entry, bad header read
   differs, a fact row after it, log       v
   on another dev, or anchored        stderr notice, exact header-only scan
   under PATH                              |
        |                                  |
        +---- per-session judgment (unchanged) ----+--> exit 0 / 1 / 2
```

### The index file

It lives at `<sessions>/.path-index.jsonl`, next to the sessions it
describes, so `KOTO_HOME` and `KOTO_SESSIONS_BASE` move it with the store and
`needed` finds it from the same `needed_store()` it already resolves. A dot
file is never a session: `session_names` skips dot entries and
`LocalBackend::list` skips non-directories. It's local only and never pushed
to a bucket.

Rows, one JSON object per line, each tagged with the format version:

```text
{"v":1,"t":"built","koto":"<version>","at":"<rfc3339>"}
{"v":1,"t":"session","name":"<name>","id":"<id>","kind":"ordinary","anchor":"<dir>"}
{"v":1,"t":"session","name":"<name>","id":"<id>","kind":"ordinary","anchor":null}
{"v":1,"t":"unreadable","name":"<name>"}
{"v":1,"t":"long","name":"<name>"}
{"v":1,"t":"continues","holder":"<name>","peer":"<pred>","peer_id":"<id or null>"}
{"v":1,"t":"import","copy":"<name>","from":"<source>","from_id":"<id>"}
{"v":1,"t":"witness","name":"<name>","dev":<n>,"ino":<n>,"born":"<ns or null>","ctime":"<ns since epoch>","size":<n>}
```

A `built` row opens every rebuilt file. `unreadable` comes only from a
rebuild or refresh that found a header it couldn't parse. A row that
wouldn't fit in 4 KiB (an anchor near the platform's path limit) is written
as `long` instead, which tells the reader to open that session's header on
every call. Removals write nothing: a removed session simply stops
appearing in the listing, and its rows are ignored until the next rebuild
drops them. The reader folds fact rows into sets, not latest-wins: a
session with three recorded anchors is a candidate for all three until a
rebuild, which keeps the ordering of concurrent appends from mattering.
Witness rows are the one exception: only a session's newest witness counts,
and it vouches only for that session's fact rows (its `session`,
`unreadable` and `long` rows) that come before it in the file. A fact row
for the session after its newest witness makes the session a candidate.
Since the rebuild and the refresh append a session's facts before its
witness (Rebuild, refresh and compaction), a crash between the two appends
leaves facts no witness vouches for, and the header is read. Continues and
import rows aren't vouched for by any witness: lineage is always read
from the holders' and copies' own files.

### Writers

Writers append only the rows lineage follows:

| Fact | Where it's written today | Row |
|------|-------------------------|-----|
| continues link | `links::write_continues` and `write_reserved_record` (`src/session/links.rs`) | continues |
| imported-from record | `src/session/import_links.rs` | import |
| cloud pull replaying reserved keys | the cloud backend's context writes (`src/session/cloud.rs`) | continues, import |

Each holds the index lock shared across its append and the write it
describes. A row that over-reports only adds a lookup; a row that's missing
hides a successor that would release PATH, so the path stays needed.

Writers append no session rows and no witnesses. Inits, adoptions, rebinds,
renames and pulls that set an anchor need no hook: each one creates or
writes a state log, giving it a ctime or inode no witness matches, so the
session is a candidate until the next refresh reads its header. The earlier
plan's hooks in `replace_log_bytes` and `claim::rewrite_header_under_lock`
go. Moving `write_local_state_bytes` (`src/session/cloud.rs`) off its
in-place `fs::write` and onto `replace_log_bytes` is no longer needed for
safety: an in-place write moves ctime like any other.

### Rebuild, refresh and compaction

A rebuild runs option A's scan plus a read of every session's continues
links and imported-from record, writes a new file, and renames it over the
old one. A refresh is the incremental form: it lstats every state log,
re-reads the header of each session with no witness or a mismatched one,
and appends fresh session and witness rows. Both take each witness from an
lstat made before the header read whose facts the session row records, so a
write between the stat and the read leaves a witness that no longer
matches: one extra re-read on the next call, never a wrong answer.

Both also fix the order: under the one index lock, a session's fact rows
(`session`, `unreadable` or `long`) are appended before its witness row,
and the rebuild writes them in that order into its new file. The two stay
separate rows. A crash between the two appends leaves new facts after the
session's newest witness, which the reader treats as unvouched (The index
file), so the session is a candidate. A witness never lands ahead of the
facts it was taken for, so a reader can't see a matching witness alongside
only the session's older anchor.

Both apply git's rule for racy index entries: a witness is written only when
the observed ctime is at least 2 seconds older than the lstat's wall time. A
write landing in the same timestamp tick as the lstat, after it, could
otherwise leave ctime and size equal on a filesystem with coarse
timestamps. A session written inside that window gets a session row but no
witness and stays a candidate until a later refresh.

The refresh runs from the housekeeping at `koto next` startup
(`handle_next`, `src/cli/mod.rs`), beside the terminal index compaction, at
most once every ten minutes, using the lock file's mtime as its clock, so a
tick pays one stat in the common case. The interval is this design's own
choice: today's housekeeping compacts the terminal index on a line-count
threshold (`terminal_index_compact_lines`, `src/cli/mod.rs:6544-6558`), not on
a timer. Ten minutes keeps the refresh's sweep off almost every tick while
holding the sessions re-read each call to the few written since the last
refresh (11 in ten minutes on the development host). It also bounds the
second cold window in Cold start. Separately, the first `koto next` of a
release that finds no index rebuilds it at once, without waiting for the
interval. It resolves the sessions base on its
own, since `KOTO_SESSIONS_BASE` can differ from the koto home that
housekeeping keys off. It costs the 0.06-second sweep plus the changed
headers. The same pass rebuilds when the index is missing, damaged, or has
more than twice as many rows as the store has sessions. All of it is best
effort; the read path is safe without it.

Writers, the refresh and a rebuild coordinate through `flock` on
`<sessions>/.path-index.lock`, which the kernel releases if a holder dies.
Writers and the refresh hold it shared across their appends. A rebuild takes
it exclusively twice, for milliseconds each: at the start to record the
file's length, and at the end to copy every row appended past that length
into the new file and rename. A writer that was between its row and its
write when the rebuild started finished before the rebuild got the lock, so
the scan sees its write; a writer that started later appended past the
recorded length, so its row is carried over. A rebuild that can't get the
lock within the log-lock wait gives up and leaves the old file, which is
still a superset.

### The read path

1. Canonicalize PATH; on failure answer 2 as today.
2. `statfs` the sessions directory, once, and stat it for its `st_dev`.
   The fast path runs only when the filesystem type is on a list of local
   types whose ctime the kernel keeps: APFS, HFS+, ext4, XFS and Btrfs. Any
   other type, or a `statfs` that fails, sends the call to the fallback, so
   a filesystem nobody listed is never trusted by default.
3. Read `.path-index.jsonl`. Missing, a `v` it doesn't know, or any line
   that doesn't parse (except a final line with no newline, which is a
   crashed append and is skipped, as the terminal index does) sends it to
   the fallback.
4. List the store's names with one `read_dir`, applying `session_names`'
   filter on the name only. An entry whose d_type isn't a directory (an
   lstat of the entry where the filesystem doesn't fill d_type) sends the
   call to the fallback: today's scan answers 2 for a symlinked session
   directory, and an lstat through the link would see the target's log. A
   listed name with no row is a candidate, not a reason to fall back: it's
   a session the index hasn't seen yet, from a new `koto init`, an older
   koto, or a renamed directory.
5. For every listed session, lstat its state log (no open) and compare
   device, inode, birth time, ctime and size with its newest witness. No
   witness, any field that differs, or a fact row for the session after
   that witness makes the session a candidate. So does a log whose `st_dev`
   differs from the sessions directory's, which catches a session
   directory mounted from another filesystem that the one `statfs` can't
   see, and a log whose lstat fails for any reason or that isn't a regular
   file. Its header is then read, and a read that fails or refuses does so
   exactly as today.
   The test is inequality, not ordering, so the clock's direction doesn't
   matter.
6. The other candidates: ordinary sessions with any recorded anchor under
   PATH (`under_dir`, whole components), ordinary sessions recorded with no
   anchor, and every `unreadable` and `long` row. Each candidate gets the
   state-file check `session_names` makes, and its real header is read. A
   header that doesn't parse sends the whole call to the fallback, so the
   answer is today's: 2 unless something else needs PATH.
7. Judge each candidate exactly as `needed()` does today. A re-read session
   whose real anchor isn't under PATH drops out like any other. For a
   running one, `held()` looks up continues rows whose `peer` is the
   session's name or whose `peer_id` is its header id, and import rows
   whose `from` is its name, then reads those holders' and copies' own
   facts with `SessionFacts::read` and applies the same resolution
   `build_directed` and `find_migrated` apply. Holders' and copies' anchors
   and links always come from their real files, never from rows; the
   session rows' ids give only the id-to-name map that resolution needs.
8. Under the cloud backend, the bucket walk runs for the same sessions as
   today, with the same limits.
9. Print and exit as today.

Why the witness is enough: it doesn't try to tell a write by an index-aware
koto from one by anything else. Every write to a state log, by any writer,
moves its ctime: `write(2)`, truncation, an `O_TRUNC` open, rename, chmod,
chown, link and unlink, and xattr changes all set it. Userland can't set it
back. On macOS `setattrlist(2)` ignores a request to set the change time
and `utimes(2)` sets it to now; on Linux only root can set it. So every
session written since the last refresh is re-read, and the cost is bounded
by write activity, not by the store. Changes that don't touch content (permissions,
owner, link count, xattrs) can only add candidates. A rename onto the path
is caught by the inode alone, since the temp file and the old log coexist at
the rename and can't share one. mtime wouldn't do: `touch -d`, `cp -p` and
`rsync -a` set it to anything. Birth time is recorded where the filesystem
has it, but safety doesn't need it: with the margin, a reused inode's ctime
is newer than the witness, and macOS lets any writer set birth time anyway.

The implementation keeps one judgment function and gives it two candidate
sources, the index and the narrow scan. Tests run both, and today's graph
path as an oracle, over the same fixture stores and require identical
answers. A debug-only environment switch makes `needed` compute both answers
and abort when they differ, and the integration suite runs with it on, so a
new write path that forgets its hook fails CI instead of shipping. The
index's own tests go in a new `tests/session_needed_index_test.rs`. Each
builds a fixture store with a refreshed index, makes a change, and checks
`needed` against the scan oracle:

1. `unaware_in_place_write_into_path_is_seen`: overwrite one session's
   state log in place with a plain `fs::write` that moves its execution_dir
   under PATH and appends no row, as a pull before v0.39.0 did. `needed
   PATH` exits 1 naming that session. This is the test that covers an
   unaware write into the path.
2. A rename onto the state log path (temp file plus rename, as a pre-index
   `koto session rebind` does) that moves the anchor under PATH: exits 1.
3. A session with no witness, created after the refresh and anchored under
   PATH: it's a candidate, the call doesn't fall back, and it exits 1.
4. A chmod on a state log outside PATH: the session is a candidate and the
   answer doesn't change.
5. A write inside the 2-second margin when the refresh runs: the refresh
   writes no witness for it, and the next call reads its header.
6. A symlinked session directory: the call falls back, matching the
   oracle's 2.
7. A sessions directory on a filesystem type not on the list, through a
   test switch on the `statfs` result: the call falls back.
8. A candidate header that doesn't parse: the call falls back, with the
   same answer as the oracle.
9. Ticks since the last refresh are re-read and nothing else outside PATH
   is opened, checked through a debug-only read counter, with no fallback.
10. A witness appended before its session's fact row: the log's real
    header is anchored under PATH, and the index holds a session row
    anchored outside PATH, a witness matching the live log, then a second
    session row also outside PATH. Only the fact row after the witness
    makes the session a candidate; its header is read and `needed PATH`
    exits 1.
11. A state log on another device than the sessions directory, through a
    test switch on the device the sessions directory reports: the session
    is a candidate and its header is read, though its witness matches, and
    the answer matches the oracle.

### Staleness, in one rule

The index is trusted only when the store's filesystem type is on the local
list, the index parses, its format is known, and every listed session entry
is a real directory; otherwise `needed` answers from the exact scan and says
so.
Inside that rule, an index that over-reports costs a few header reads, a
session it has never seen is a candidate, and a session it has seen can't
hide from PATH: any write since its witness moved the log's ctime, size or
inode, so its header is read.

#### Cold start

A cold index has no witnesses, so every session is a candidate (or, with no
file at all, the call goes to the fallback), and a call costs about what the
fallback costs. On a development host whose store held 9,731 entries, the
header-only scan took 2.11 seconds while a test suite loaded the host, timed
on 2026-11-28. `needed` writes nothing, so it can't warm the index itself.
The 2-second requirement has one named exception for this, limited to two
windows:

1. **After an upgrade.** The first `koto next` of the first release that
   has the index, finding no `.path-index.jsonl`, builds it in its startup
   housekeeping before it returns, best effort and under the same lock as
   any rebuild. The window runs from the upgrade to the end of that
   rebuild. `needed` can't build the index, and
   `koto session path-index rebuild` ends the window sooner.
2. **An index lost or damaged later.** If the file goes missing, empty or
   unparseable after that, the window runs until the first housekeeping
   check after the damage: at most ten minutes of `koto next` activity.
   With no koto run at all, the window has no wall-clock end, but nothing
   goes stale in it either: no session's state changes unless koto runs.

Inside either window every call answers exactly, from the scan, and prints
the stderr line shown under Decision 2, which names
`koto session path-index rebuild` as the fix. Neither window can remove a
live instance; it only costs time. Outside them, a call that finds a cold
index is a bug.

### Cost

The figures in the middle column come from a development host whose store
held 9,731 entries (9,662 state logs), all measured while a test suite ran
(load about 3.2 to 4.0); no quiet window was measured for them.

| | Today (development host, loaded) | Ten times |
|---|---|---|
| Today's `needed` (graph scan plus header pass) | 5.26 s (1.65 to 6.55 s in the earlier read) | about 220e9 instructions, 16 to 65 s |
| Option A, the fallback (header pass) | 2.11 s (1.07 s quiet in the earlier read) | about 48e9, about 10 s quiet |
| Readdir plus four lstats per session (the earlier draft's sweep) | 0.93 s | |
| The earlier draft as written (sweep plus cloud-touched headers) | about 2.1 s | |
| Readdir plus one lstat per state log | 0.06 s | estimated 0.6 s |
| Option B, the shipped route, per call (estimated) | 0.1 to 0.2 s | the sweep plus a larger index parse |

The fast path is one `statfs`, one directory listing, the index parse, one
lstat per listed session, and opens only for candidates. Its header count
is projected, not measured: it tracks how many sessions were written since
the last refresh. On the development host 11, 47 and 214 state logs had a
ctime within the last 10 minutes, hour and day, and a header read cost about
0.22 ms loaded, so those re-reads come to roughly 2 to 50 ms. Twenty
candidates take an estimated 2 to 4 seconds of gate time loaded. At ten
times the store the lstat sweep alone is an estimated 0.6 seconds loaded,
past the 0.5-second design target. A path with many sessions under it (a
workspace root rather than an instance) costs what those sessions cost, as
it does today.

What would bring the cost back to O(sessions under PATH) is knowing that no
pre-index koto can write to the store, for example a store layout version
every writer honors; today only the reader crate checks
`.koto-store-layout` (`koto-session-reader/src/source.rs`). That's future
work.

### Old terminal sessions

The scan doesn't look at status: a session cancelled months ago costs the
same as a running one, and so does a closed anchor, so cancelling abandoned
runs doesn't make today's verb faster. Under the index they cost a couple of
rows and one lstat each, and are opened only when they're under PATH or were
written since the last refresh. Pruning would shrink the scan, the index and
the stats, but store pruning is on hold, and this design neither waits for
it nor changes what prune keeps.

### The niwa side

niwa's per-path contract and budgets stay as they are: one command per
path, exit status only, 10 seconds per run, 30 seconds per step, and on
main the 30-second pass deadline.

- **Per-call target.** Twenty candidates in one 30-second step need well
  under 1.5 seconds a call, and less once the pass deadline's git reads and
  removals are counted. The estimate is 0.1 to 0.2 seconds a call loaded at
  today's size, which puts twenty candidates at about 2 to 4 seconds of gate
  time.
- **Budgets.** No change. The step budget and pass deadline bound the worst
  case of every implicit reap; with fast calls they stop binding, and with a
  stale index the fallback still answers several candidates per pass and the
  rest are asked again next pass, which is the gate's existing behavior.
- **A once-per-pass preflight.** niwa runs the `[session.before_remove]`
  command per candidate with no state between runs
  (`internal/cli/removal_gate.go`). It gains an optional `preflight`
  command, run once at the start of a reap pass, before the first ask, and
  reused by every gate the pass builds. A non-zero exit, a timeout or a
  failure to start keeps every candidate in the pass, with the preflight's
  last non-empty line as the reason. Commands that gate outside a pass
  (destroy's preflight, watch's discard) run it once per invocation. The
  per-candidate command and its exit contract don't change.
- **The `--help` probe.** It guards a koto older than 0.27.0, which had no
  verb, and today runs before every real call. dot-niwa moves it into
  `preflight`. Today it falls open (`|| exit 0`), letting a removal go
  ahead under a koto without the verb; in the preflight such a koto exits
  non-zero with a line naming the version it needs, and every candidate is
  kept, the direction D4 asks for. The path-gone and no-koto guards stay
  per candidate, and the preflight exits 0 when no koto is on `PATH` so
  that guard still decides.
- **Batching** stays a rejected alternative (Decision 1, option C).

## Implementation Approach

The phases are the implementation issues, in order. Each lands on its own.
Phases 2 and 3 need phase 1, and phase 5 needs a niwa release carrying
phase 4; the rest are independent of each other.

### Phase 1: The index file, its writers, refresh and rebuild

Add `.path-index.jsonl` with its row format, the shared-lock append of
continues and import rows at the writers in the table above, the rebuild
and the housekeeping refresh with stat-before-read witnesses appended after
their sessions' fact rows and the 2-second racy margin, the refresh and
compaction trigger at `koto next` startup, the first-run rebuild when no
index exists, and
`koto session path-index rebuild`. No hook goes in
`rewrite_header_under_lock` or `replace_log_bytes`, and
`write_local_state_bytes` stays as it is. Touches `src/session/links.rs`,
`src/session/import_links.rs`, `src/session/cloud.rs`, `src/cli/mod.rs`
and a new module beside `src/engine/terminal_index.rs`.

### Phase 2: `needed` reads the index

Split `needed()` into one judgment over two candidate sources, add the
staleness rule, the `statfs` allowlist and d_type refusal, the five-field
witness comparison with the fact-row order and the device and lstat checks,
the stderr notice, keep the graph path as a test oracle, and
add the debug check and the index tests above; touches
`src/session/needed.rs`, `src/session/hierarchy/` (to read one session's
facts and lineage without a scan) and the `session needed` section of
`docs/guides/cli-usage.md`.

### Phase 3: `koto session path-index status`

A read-only verb that prints rows, listed sessions, sessions with no witness
or whose log differs from it, unreadable and long rows, the last rebuild and
refresh, and whether `needed` would trust the index, as text and `--json`;
touches `src/cli/mod.rs`, `src/cli/session.rs`, the CLI guide and the
koto-user skill's reference.

### Phase 4: niwa gains a once-per-pass `preflight`

Add the optional `preflight` command to `[session.before_remove]` with the
behavior described in the niwa section: it runs once per pass rather than
per candidate, and a failing preflight keeps every candidate; touches
niwa's `internal/config/session.go`, `internal/cli/removal_gate.go` and the
pass code (`internal/cli/pass.go`, `internal/cli/reap_worktrees.go`).

### Phase 5: dot-niwa moves the probe into `preflight`

Once a niwa release with phase 4 ships, move the `koto session needed --help`
guard from the per-candidate command into `preflight`, so the probe runs
once per pass rather than per candidate and a koto without the verb still
means keep. Keep the path-gone and no-koto guards per candidate, and update
the comment; touches dot-niwa's `.niwa/workspace.toml` only.

### Phase 6: niwa budgets

No change is planned: niwa keeps its 10-second run timeout, 30-second step
budget and 30-second pass deadline. If the acceptance check shows
time-ran-out keeps while `koto session path-index status` reports a trusted
index, that's a niwa issue against `defaultRemovalGateBudget` and
`passDeadline`, filed then with the timings.

### Reading the acceptance checks once it ships

Both run on a host whose store is at its 2026-11-27 size or larger (at
least 9,493 sessions), with the index trusted
(`koto session path-index status`), outside both cold windows. A third check
covers the exception: after upgrading a host with no index, the first
`koto next` leaves a trusted index, and `needed` falls back only until then.

1. Run the gate's own call, `koto session needed <path>`, against each
   finished instance, timing each one. Every answer comes back in under two
   seconds, and its exit code and line match what the fallback gives for
   the same path.
2. Run one reap pass over at least twenty candidate instances and read its
   stderr. No `niwa: kept ...` line carries a time-ran-out reason:
   `before_remove timed out`, `time ran out before it could ask`, or
   `the pass's time ran out`.

## Security Considerations

**A wrong index can't remove anything a correct one would keep.** The
reader trusts the index only for absence, and only while the session's
state log matches its newest witness in all five fields. A stale or forged
row placing a session under PATH costs a header read. A session with no row
is a candidate. A missing continues or import row hides a successor that
would release PATH, so the path stays needed. Any write to a state log
since its witness, by any koto release or any other tool, moves its ctime,
so the fast path reads the real header.

**In-place writers.** These are the writers known to overwrite a state log
without a rename. Each write moves the log's ctime, and its size when the
length changes, so the session is a candidate on the next call and its real
header is read:

| Writer | Releases | What the route does |
|--------|----------|---------------------|
| cloud pulls (`sync_pull_state`, `force_pull_session`), `fs::write` | before v0.39.0 (a4b162b7) | ctime moves; candidate, header read |
| `rewrite_header_identity`, `fs::write` | before v0.39.0 | ctime moves; candidate, header read |
| pulls that left no sync stamp and no `version.json` | before v0.23.0 (8a52409d) | ctime moves; nothing here depends on stamps |
| `write_local_state_bytes` (`src/session/cloud.rs`, about line 4888), for accept-remote child reconciliation (`koto session resolve --children`) and the supersede fence's adoption (`src/session/cloud_supersede.rs`) | through 0.43.0, and still today | ctime moves; candidate, header read |
| `rewrite_tail` (`src/engine/persistence/append.rs`), repairing a merged last line | current | bytes past the header only; ctime moves anyway |
| outside tools (editors, `cp`, sync clients) | any | ctime moves, or the inode changes on a rename |

**Headers damaged outside koto.** Today a header that stops parsing anywhere
in the store turns every answer into 2. koto writes headers by rename, so
its own crashes can't tear one. A header damaged in place or by rename moves
the log's ctime, so the fast path reads it, finds it doesn't parse, and
falls back to the exact scan: today's answer.

**What the route assumes.** The store is on a local filesystem whose ctime
the kernel keeps. The `statfs` check enforces that as an allowlist: only
APFS, HFS+, ext4, XFS and Btrfs take the fast path, and every other type
(network shares, FUSE, 9p and drvfs, virtiofs, vboxsf, Ceph and anything
unknown) goes to the fallback, as does a failed `statfs`. A session
directory mounted from another filesystem passes that one check, so each
log's `st_dev` is compared with the sessions directory's, and a log on
another device is a candidate whose header is read, as is a log whose
lstat fails or that isn't a regular file. The clock isn't stepped back
onto a witnessed tick while a same-size in-place header edit lands; the
2-second margin and nanosecond ctimes on APFS, ext4, xfs and btrfs make
that negligible. No koto writer modifies a state log
through mmap, where a later store to an already-dirty page needn't move
ctime. A session directory replaced by a symlink is caught from the
listing, so the fast path never follows one.

**Tampering.** The index sits in the sessions directory with the store's
permissions and is opened without following symlinks, as headers are. Anyone
who can rewrite it can already remove the instance or the sessions
themselves, so it adds no new boundary. It records names, ids, anchor paths
and file identities that the store beside it already exposes, and it never
leaves the host.

**Cloud backend.** Each bucket walk is unchanged (the concurrency amendment
to D7 is in `docs/designs/current/DESIGN-session-needed-path-index.md`): it runs for
the same running sessions under PATH, with koto#501's limits of 64 pointers, 16
members and 50 requests. The index covers only the local sessions
directory, and the bucket's own name index (`src/session/name_index.rs`) is
separate and untouched.

## Consequences

### Positive

- A `needed` call opens files for the sessions under PATH, their lineage
  and any session written since the last refresh, so header reads stop
  growing with every session koto ever ran.
- Twenty candidates fit one reap pass with niwa's budgets unchanged, and
  time-ran-out keeps stop hiding real answers.
- Terminal, cancelled and closed sessions cost one lstat each per call
  instead of a dozen file operations.
- Safety doesn't depend on which koto release, or which tool, wrote a log.
- The continues and import rows give koto a reverse-lineage lookup without
  a scan, which is the root koto#666 names for holder and direct-report
  reads, and which the local continued-by mirror proposed in
  `docs/designs/DESIGN-koto-holder-and-reports-reads.md` could later replace.
- The fallback is about five times cheaper than today's scan, and the
  `--help` probe runs once per pass instead of once per candidate.

### Negative

- While the index is cold (after an upgrade until the first run builds it,
  or after it's lost until the next housekeeping check), every call costs
  the exact scan, about 2.11 seconds on a loaded development host.
- Every write path that writes a continues link or an imported-from record
  must append a row; a new path that forgets keeps paths a successor should
  release, until a rebuild.
- Each refresh appends a session row and a witness for every session written
  since the previous one, so the index grows with write activity and needs
  compaction.
- Sessions written since the last refresh are read on every call. A store
  where most sessions were just rewritten costs about what the fallback
  costs until the next refresh.
- The per-session lstat keeps the call O(store): an estimated 0.6 seconds
  loaded for the sweep alone at ten times today's store, past the
  0.5-second target.
- On a filesystem type not on the local list, or with a symlinked session
  directory, every call costs the fallback, and a session directory
  mounted from another device has its sessions re-read on every call.
- `koto session path-index` and niwa's `preflight` are new user-facing
  surface to document and keep.

### Mitigations

- The both-answers debug check fails CI when a tested write path skips its
  hook, and the index tests pin the unaware-writer, racy-margin, symlink,
  unlisted-filesystem, other-device, row-order and bad-header cases.
- Housekeeping compacts when rows pass twice the session count.
- The stats can be replaced once every koto writer honors a store layout
  version.
- The stderr line names the failed check and the fix, and
  `koto session path-index status` shows the state and every session whose
  log no longer matches its witness, so a slow gate is never a mystery.
- The verb surface is two subcommands documented with `session needed`;
  `preflight` is one optional field.
