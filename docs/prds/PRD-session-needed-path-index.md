---
schema: prd/v1
status: Accepted
absorbed:
  - docs/briefs/BRIEF-session-needed-path-index.md
problem: |
  A workspace manager's removal gate runs `koto session needed PATH` once per
  candidate instance, under a time budget. On a store of about 9,500 sessions
  each call reads every session header, and under the cloud backend each
  running session under PATH adds a serial bucket walk of about a quarter
  second. Calls outrun the budget, and the gate keeps instances nothing runs
  in. The gate's own ten-second timeout sits close to koto's measured time on
  a busy host.
goals: |
  Outside the design's two cold-index windows, every needed call answers in
  under two seconds on a store of at least 9,500 sessions, on either backend,
  for an instance with up to sixteen running sessions, with the answers and
  exit codes koto gives today. The gate's timeout is stated against koto's
  measured time.
---

# PRD: Answering session needed fast at store scale and on the cloud backend

## Status

Accepted

Absorbed [BRIEF-session-needed-path-index](docs/briefs/BRIEF-session-needed-path-index.md); carried in Absorbed Brief.

## Absorbed Brief

A workspace manager asks `koto session needed PATH` once per candidate
instance before it removes anything, under a fixed time budget, one call
after another. A call that doesn't answer in time keeps the candidate, which
is safe but for the wrong reason. The call's time grows with the store and,
under the cloud backend, with one serial bucket walk per running session, so
a store of about 9,500 sessions or an instance with many running sessions
outruns the budget. The design that settles the store-scan half is
`docs/designs/DESIGN-session-needed-cost.md`; it leaves the bucket walk
untouched.

What the manager should get is a real answer for each of at least twenty
candidates in under two seconds, on a store of at least 9,500 sessions,
under either backend, with the answers, exit codes and keep-on-doubt behavior
koto gives today, and a gate timeout stated against koto's measured time. The
journeys are a removal pass over twenty finished instances, an operator
asking about an instance with a dozen running sessions on a cloud-backend
host, and a koto upgrade onto a host with no index. Out of scope are changing
what `needed` answers, the continues relation and lineage removal, pruning
old sessions, and the manager's once-per-pass check.

## Problem Statement

`koto session needed PATH` answers whether a running session still needs a
directory. A workspace manager runs it as its removal gate, once per
candidate instance, serially, under a time budget. A call that doesn't
answer in time keeps the candidate, which is safe but wrong: nothing running
needs it, and the instance stays on disk.

Two costs sit in each call. The local read scans every session header, so
the cost follows the store, not the path: 1.65 to 6.55 seconds on a loaded
host at about 9,600 sessions. The merged design in
`docs/designs/DESIGN-session-needed-cost.md` settles how to remove it, with
a path index, and leaves several implementation points open.

The second cost isn't in that design, which leaves the bucket walk
untouched. Under the cloud backend, each running session under PATH gets its
own bucket walk, one after another, each about 0.25 seconds of network wait.
Measured on a macOS host (load 15 to 20, a real store of 809 sessions,
read-only): today a call on a real instance path takes a median 0.25 seconds
and at most 1.29 seconds over 61 instance paths. The home directory, with 45
sessions under it, took 11.1 seconds under the cloud backend against 0.56 to
0.95 seconds with a local-backend configuration over the same store; one
instance with 5 sessions took 1.47 to 1.73 seconds against 0.21 to 0.37. The
index doesn't touch that wait, so an instance with more than about six
running sessions misses two seconds with a perfect index.

The workspace's removal gate times out at ten seconds
(tsukumogami/dot-niwa#87). On a loaded host a call has taken about that
long, so the gate killed it and kept the instance.

## Terms

These come from the merged design and are used here as it defines them. The
index is `.path-index.jsonl` in the sessions directory. A witness is the
record of a state log's device, inode, birth time, ctime and size, taken
before the header read it vouches for. A fact row is an index row holding a
session's anchor, kind, id or lineage link. koto trusts the index when it is
present, parses, and passes every check in the design's staleness rule;
`koto session path-index status` says whether it does. A bucket walk
returns released (a later member is anchored outside PATH), kept (every later
member was read and none is outside), or unchecked (something couldn't be
listed, read or afforded; the path stays needed). The cold-index windows are
the span after an upgrade until the first `koto next` builds the index, and
after a loss until the next housekeeping check. While one is open each call
costs one exact scan and prints one stderr line, and a window closes once the index is built (a later loss opens a new one).

## Goals

- A real answer for every candidate inside two seconds, at 9,500 sessions or
  more, on both backends, for an instance with up to sixteen running
  sessions. A call that falls back to the exact scan inside a cold-index
  window is the one exception.
- The same answers, lines and exit codes as today, and any session or read
  that can't be judged keeps the path.
- A gate timeout that is stated against a measured koto time, with margin.

## User Stories

- As a workspace manager's removal gate, I want each `needed` call on a store
  of 9,500 sessions to return in under two seconds, so a pass over twenty
  candidates asks about all of them and removes the ones nothing runs in.
- As an operator on a cloud-backend host, I want an instance with a dozen
  running sessions answered in about two rounds of one bucket read, so I
  don't wait for twelve in a row.
- As an operator upgrading koto, I want a missing or damaged index to cost one
  exact scan per call and one line telling me the fix, never a wrong answer.
- As a maintainer of the workspace configuration, I want the gate's timeout
  justified against measured koto times, so a busy host doesn't keep
  instances for a bound that was never checked.

## Requirements

### Functional

- **R1. Index answer.** When koto trusts the index, `needed` reads the header
  of the sessions the index places under PATH and of any session the
  witness can't vouch for, and no other.
- **R2. Exact fallback.** When the index is missing, damaged, unreadable,
  stale in a way the staleness rule names, or the store is one the design
  excludes (a symlinked session directory, a header that doesn't parse, a
  filesystem type off the design's list), `needed` answers from an exact
  scan of session headers. It prints exactly one stderr line, which names
  the cause and, where a command fixes it, that command, and the answer
  line stays the last line of stdout. It never turns a needed path into a
  not-needed one.
- **R3. Same answers.** For every path, the answer, the printed line and the
  exit code with the index equal what today's graph scan gives, including
  paths with unreadable sessions, unfinished runs, unreadable continues
  links and imported copies. The design's reviewer note that a fast-path
  line can differ from the scan's when a writer left an unreadable continues
  link is closed by making the lines byte-equal.
- **R4. Index verbs and upkeep.** `koto session path-index rebuild` builds the
  index. `koto session path-index status` reports, as text and `--json`,
  the row count, the sessions listed, those with no witness or a changed
  one, the last rebuild and refresh, and whether `needed` would trust the
  index. `koto next` builds the index when none exists and refreshes it as
  the design says.
- **R5. Open points of the merged design are decided and recorded** in the
  design, each with its reason and an expected behavior:
  - which step updates the lock file's modification time that serves as the
    ten-minute refresh clock;
  - how filesystem types are matched (macOS names from `f_fstypename`, Linux
    `statfs` magic numbers, with the ext4 magic also covering ext2 and ext3),
    and that an unlisted type takes the fallback;
  - how a Btrfs subvolume's own device number is handled, so a store with a
    subvolume per session doesn't reread every session each call;
  - that every test and debug switch, including those on the `statfs` result
    and the sessions directory's device, is compiled out of release builds;
  - that the id-to-name map is rebuilt or checked so a header identity
    rewrite can't leave it stale;
  - that the fast path's anchor test is the same `under_dir` call on the same
    value `needed` makes today;
  - that a session with a fact row after its newest witness is re-read, and
    no longer stays a candidate on every call after the next refresh.
- **R6. Concurrent bucket walks.** Under the cloud backend, `needed` runs the
  per-running-session bucket walks concurrently with at most 8 in flight,
  so a path with up to sixteen running sessions waits about two rounds of
  the longest walk, not the sum.
- **R7. Concurrency changes only speed.** A walk that fails or times out
  still answers needed (unchecked), exactly as now. Each walk keeps its own
  limits from koto#501 (64 pointers, 16 members, 50 requests); no budget is
  shared between walks. The printed line names the session whose name sorts
  first among those that need the path, whatever order the walks finish in.
  The flag that says the owner has ended keeps its meaning.
- **R8. Lineage dependence.** The index reads the continues relation and
  session lineage no more than `needed` reads them today, and the design
  names each place the index and the lineage meet, so the effort that
  removes lineage can find them.
- **R9. Design record.** The design records today's per-instance figures
  (median 0.25 s, maximum 1.29 s over 61 instance paths), and a new decision
  to walk concurrently with its measurement, as an amendment to its
  statement that the bucket walk is untouched. The amended design stays in
  the same pull request as the code.
- **R10. Gate timeout.** The pull request states the workspace gate's
  timeout against the worst `needed` time measured on the development host
  under load, over the instance paths (local and cloud-backend, including one
  with more than six running sessions), and the timeout is at least three
  times that worst time. If it isn't, the workspace configuration's timeout
  is changed in a separate change in that repository, and that is the only
  change this work makes there.

### Non-functional

- **R11. Time.** With the index trusted (`status` says so before timing), on a
  generated store of at least 9,500 sessions, `needed` answers each of at
  least twenty paths, a mix of needed and not-needed, in under two seconds,
  measured on the development host under whatever load it has and recorded
  with the load average.
- **R12. Cloud time.** On a cloud-backend instance with more than six and up
  to sixteen running sessions, `needed` answers in under two seconds. The
  home-directory case (45 sessions) is measured and recorded, and is not a
  gate case: it isn't held to two seconds.
- **R13. Bounded load.** No call has more than 8 bucket reads in flight, and a
  call issues no more bucket requests than today's serial walk does when it
  runs the same sessions.
- **R14. Read-only.** `needed` writes nothing: not the index, not the sessions
  directory, not the bucket.

## Acceptance Criteria

Same answers and fallback:

- [ ] Fixture stores include: a running session anchored under PATH; one whose
  later lineage member is anchored outside PATH (released); an unreadable
  session; an unreadable continues link; an imported copy; a terminal and a
  cancelled session. A test runs each path through today's graph scan (kept
  as the oracle), the index route and the fallback, and the answer, line and
  exit code are equal across the three.
- [ ] A running session whose anchor moved under PATH after the last refresh
  makes `needed` exit 1 naming that session, for each of these writes: an
  in-place same-size write, a rename onto the log, a write inside the
  2-second racy margin, a session with no witness, a fact row after the
  newest witness, a log on another device, and a mode change.
- [ ] Removing, truncating and corrupting the index, a symlinked session
  directory, a header that doesn't parse and an unlisted filesystem type each
  give the same answer as the scan, one stderr line naming the cause, and the
  answer line last on stdout. For a path a running session holds, the exit
  code is 1.
- [ ] A debug read counter shows a trusted index makes `needed` read exactly
  the headers of the sessions the index places under PATH plus those with no
  witness or a changed one, and no others, on a fixture of each kind.
- [ ] `status` reports "not trusted" for a missing, damaged and stale index,
  and names the same cause as the stderr line.
- [ ] Each open point in R5 has a decision in the design and a test with an
  input and an expected result; a release-build check shows no switch forces
  the trusting branch.
- [ ] After a run of `needed`, the index file and the sessions directory are
  byte-identical, and a fake bucket records no write.

Index verbs:

- [ ] `rebuild` creates an index that `status` reports as trusted; `status`
  `--json` has the fields R4 lists; a `koto next` on a store with no index
  builds it, so `needed` stops falling back; a refresh runs after the
  ten-minute clock R5 names and not before.

Concurrency:

- [ ] With a fake bucket reader that waits 100 ms per read and sixteen running
  sessions, each walk making one read, a path answers in under 400 ms and
  the largest number of reads in flight is exactly 8; with eight sessions it
  answers in under 250 ms. The answers equal the serial walk's for released,
  kept and unchecked outcomes, alone and mixed in one call.
- [ ] Over those fixtures the fake bucket's request count with concurrent
  walks is at most the count of a serial walk over the same sessions that
  stops at the same point as today's code (R13's baseline), and equals it
  where no walk is skipped.
- [ ] A fixture where the first-sorted session's walk finishes last, and others
  fail or time out earlier, still prints the line naming the first-sorted
  session that needs the path, and an unchecked walk still answers needed.
- [ ] A walk that uses its 50 requests doesn't reduce another walk's budget; a
  listing over 64 pointers, a lineage over 16 members and a walk that hits 50
  requests each answer unchecked, as today.
- [ ] The owner-ended flag gives the same answers with concurrent walks as with
  serial ones over the fixtures above.

Measurement:

- [ ] A script generates a store of at least 9,500 sessions of the real
  store's shape (a mix of terminal, cancelled and running sessions, with
  header sizes and anchors drawn from the real store) in a scratch directory,
  using `KOTO_SESSIONS_BASE` and `KOTO_HOME`, with a fixed seed; the
  measurement writes only there.
- [ ] On that store each of at least twenty paths answers in under two seconds,
  every call timed and the load average recorded, and the answers equal the
  scan's.
- [ ] On a cloud-backend instance with more than six running sessions, the
  read-only measurement is run before and after the concurrency change; the
  after figure is under two seconds; both figures, and the home-directory
  figure, are in the pull request.
- [ ] A path that can't be resolved still exits 2.

Documentation and settlement:

- [ ] The design lists today's figures, the concurrency decision with its
  measurement, and each place the index meets the continues relation.
- [ ] The pull request states the gate's ten-second timeout against the
  measured worst time, with the three-times rule applied; the workspace
  configuration changes only if the rule fails.
- [ ] The koto-user skill and the CLI guide describe the new verbs and the
  stderr line, and `cargo test --test doc_names`, clippy and fmt pass.

## Out of Scope

- Changing what `needed` answers, the owner-ended flag's meaning, its keep for
  anything unreadable, and exit codes 0, 1 and 2.
- Removing the continues relation or session lineage; another effort owns it.
- Pruning old terminal sessions from the store.
- The workspace manager's once-per-pass check (phases 4 to 6 of the merged
  design), and any workspace configuration change other than the gate's
  timeout, and that only when R10 requires it.
- Changing the per-walk limits from koto#501.

## Known Limitations

- A call inside a cold-index window answers by the exact scan, which can take
  more than two seconds on a loaded host. This is the design's one named
  exception.
- Concurrent walks lower the wait, not the request count.
- A path with more than sixteen running sessions, the home directory
  included, takes more rounds and isn't held to two seconds.

## Decisions and Trade-offs

- **The index design is not reopened.** The merged design's choices stay; this
  PRD adds requirements, closes its open points and amends one statement.
- **Concurrency inside one call.** Callers ask serially and that isn't ours to
  change, so the call overlaps its own waits.
- **A fixed bound of 8.** Eight in flight turns sixteen running sessions into
  two rounds, about 0.5 seconds of wait at 0.25 seconds a walk. A
  user-tunable bound would let a configuration flood the bucket.
- **The gate timeout is judged by a rule, not a guess.** Three times the worst
  measured time leaves room for a loaded host without raising a bound that
  already holds.
