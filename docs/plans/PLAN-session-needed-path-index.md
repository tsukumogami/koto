---
schema: plan/v2
status: Active
execution_mode: single-pr
split_mode_source: none
tracking_level: none
upstream: docs/designs/DESIGN-session-needed-path-index.md
milestone: "Session Needed Path Index"
step_count: 7
---

# PLAN: Session needed path index

## Status

Active

## Scope Summary

This plan builds the path index that `koto session needed` reads, with its exact fallback, the `path-index` verbs and the housekeeping refresh. It also makes the bucket walks of one call run concurrently, at most 8 at a time, and measures the result.

It covers the design's whole slice: the index and the read path, the stale and damaged cases that must keep a path needed, the concurrency amendment for the cloud backend, the measurement on a generated store of at least 9,500 sessions and on a cloud instance with more than six running sessions, and the statement of the removal gate's timeout against the measured time. The answers `needed` gives, its flag and its exit codes don't change.

## Decomposition Strategy

Walking skeleton. Step 1 crosses the whole path the design opens on a three-session scratch store: the rebuild verb writes the index, `needed` reads it, and the answer equals the no-index answer. Every later step adds one observable behaviour on top: the safety cases, the upkeep, the status verb, concurrent walks, the measurements and the gate statement. The work lands in one pull request, so the default consolidated delivery applies and no split condition fires.

## Steps

### Step 1: needed answers from a rebuilt index and matches the fallback on a small store

**Goal**: The `koto session path-index rebuild` verb writes `.path-index.jsonl` for a three-session scratch store (one running session anchored under an instance directory, one terminal, one running session anchored elsewhere), and `koto session needed <dir>` reads it and prints the same line and exit code it prints with no index.

**Acceptance Criteria**:

- [ ] After `rebuild`, `needed` on the instance directory prints the same stdout line and exits with the same code as it does after the index file is deleted.
- [ ] With the index deleted, `needed` prints exactly one notice line on stderr and the answer line is the last line of stdout; with the index present it prints no notice.
- [ ] `needed` on a directory with no session under it exits 0 ("not needed") with the index and without it.
- [ ] After `needed` runs, the index file and the sessions directory are byte-identical to before.

**Check**: In a scratch store (`KOTO_SESSIONS_BASE` and `KOTO_HOME` under a temporary directory) run `koto session path-index rebuild`, then `koto session needed <instance dir>; echo $?`, delete `.path-index.jsonl`, run the same `needed` again, and compare: same line, same exit code, one stderr notice only on the second run.

**Dependencies**: None

**Files**: `src/session/path_index.rs`, `src/session/needed.rs`, `src/cli/session.rs`

### Step 2: a changed, new or damaged session never turns needed into not-needed

**Goal**: Every way the index can disagree with the store (a write after the witness, a session added since the rebuild, a damaged or unknown-version index, an unlisted filesystem type) makes `needed` read the header or fall back, so the answer never changes from needed to not-needed because of the index.

**Acceptance Criteria**:

- [ ] After each write kind that can change an anchor (init, adopt, rebind, rename, relocate, `rewrite_header_identity`, a pull setting an anchor), `needed` answers as the graph-scan route does on the same store.
- [ ] A session with a fact row after its newest witness is read, not trusted; a session with no row is read.
- [ ] A missing index, a line that doesn't parse, an unknown row type, an unknown version and a torn final line each send the call to the exact fallback with one stderr notice; a torn final line from a crashed append is skipped as the terminal index skips it.
- [ ] Faking an unlisted filesystem type (debug build only) sends the call to the fallback.
- [ ] An unreadable header and an unfinished session keep the path needed, with and without the index, with equal lines.
- [ ] A release binary holds no `KOTO_TEST_PATH_INDEX_` string.

**Check**: Run `cargo test --test session_needed_index_test` and see every case pass; run `cargo build --release` and `grep -c KOTO_TEST_PATH_INDEX_ target/release/koto` prints 0.

**Dependencies**: Step 1

**Files**: `src/session/path_index.rs`, `src/session/needed.rs`, `tests/session_needed_index_test.rs`

### Step 3: koto next keeps the index current and the writers record lineage rows

The housekeeping refresh runs at most every ten minutes on the lock file's mtime, a first `koto next` with no index builds it, and the continues, import and cloud-replay writers append their rows under the shared lock.

### Step 4: path-index status says whether the index is trusted

`status` prints the index's row counts, age and trust verdict in text and `--json`, and names the reason when it isn't trusted.

### Step 5: bucket walks of one call run concurrently, at most 8, with the same answer

The walks of the running sessions under PATH overlap on scoped threads and fold in name order, so a fake bucket with 100 ms reads answers sixteen sessions in under 400 ms with exactly 8 reads in flight, and the line, exit code and request count equal the serial walk's.

### Step 6: needed answers twenty paths in under 2 s on a generated 9,500-session store, and a cloud instance with more than six running sessions in under 2 s

A seeded store generator and timing probe record the results, and the cloud before and after figures are measured read-only on a real instance.

### Step 7: the removal gate's timeout is stated against the measured worst time

The pull request states the gate's ten-second timeout against the measured worst time with a three-times margin, and a change to the workspace configuration is made, in its own repository, only if the rule fails.

## Implementation Sequence

The steps run in order. Steps 2, 3 and 5 depend only on step 1 and on each other as the dependencies say, so 5 can proceed beside 2 and 3; step 6 waits for all of them. The plan's owner details step 3 after step 2's work reaches its terminal, and each later step the same way, in a commit that touches only this file.
