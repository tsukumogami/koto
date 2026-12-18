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

**Goal**: `koto next` refreshes the path index at most every ten minutes (the lock file's mtime is the clock, claimed as the design's Decision 1 says), builds it when none exists, and the continues, import and cloud-replay writers append their lineage rows under the shared index lock, so `needed` stays on the index route without a manual rebuild.

**Acceptance Criteria**:

- [ ] A first `koto next` on a store with no index builds one; `needed` then prints no notice.
- [ ] A second `koto next` within ten minutes leaves the index file untouched; once the lock file's mtime is older than ten minutes (or in the future) the next `koto next` refreshes it, and two ticks racing on the same expired clock refresh once.
- [ ] A refresh re-reads every session with no witness, a witness that differs from its log, or a fact row after its newest witness: it takes the lstat first, rereads the header, appends the fact rows, then the witness (only when the ctime is at least 2 s old), so the session stops being a candidate.
- [ ] An index with more than twice as many rows as the store has sessions, or one that is missing or damaged, is rebuilt by the housekeeping pass.
- [ ] The refresh resolves the sessions directory the way `needed` does, so a store under `KOTO_SESSIONS_BASE` is refreshed, not the koto home's.
- [ ] A refresh or build that fails, or can't get the lock, leaves the tick's own result unchanged: `koto next` answers as it would without the index.
- [ ] A session continued with `--continues`, an import and a cloud-replay each append their `continues` or `import` row under the shared lock before the write it describes, and `needed` releases a path through a successor created after the last rebuild with no notice.
- [ ] The step 1 and step 2 cases in `tests/session_needed_index_test.rs` still pass.

**Check**: Run `cargo test --test session_needed_index_test` and see every case pass, including the refresh, oversized-index, failed-refresh and appended-row cases; then in a scratch store run `koto next` twice and compare the index's mtime and bytes.

**Dependencies**: Step 2

**Files**: `src/session/path_index.rs`, `src/session/needed.rs`, `src/session/links.rs`, `src/session/import_links.rs`, `src/session/cloud.rs`, `src/cli/mod.rs`, `tests/session_needed_index_test.rs`

### Step 4: path-index status says whether the index is trusted

**Goal**: `koto session path-index status` reports what the index knows and whether `needed` would trust it right now, in text and with `--json`, reading the same sessions directory `needed` reads and writing nothing.

**Acceptance Criteria**:

- [ ] Text and `--json` carry the row count per row type, the number of sessions listed in the store, how many of them `needed` would read as candidates for having no witness, a witness that differs from the log, or a fact row after the newest witness, the last rebuild (`built` row) and the refresh clock's age (the lock file's mtime).
- [ ] The verdict is `trusted` exactly when `needed` would take the index route, and otherwise names the same cause `needed`'s stderr notice names: a missing index, a damaged one (unknown version, unknown row type, a line that doesn't parse), an untrusted filesystem, or a session entry that isn't a real directory. The verdict and `needed` are computed by the same code, not restated.
- [ ] An oversized index and an expired refresh clock are reported as facts beside the verdict; neither makes the verdict untrusted.
- [ ] `status` leaves the index and the lock file byte-identical with the same mtimes, on a trusted index and on an untrusted one.
- [ ] `status` exits 0 whenever it could read the store, whatever the verdict, and 2 when the sessions directory can't be found or listed.
- [ ] The `session needed` section of `docs/guides/cli-usage.md` documents `path-index rebuild` and `path-index status`, and the koto-user skill's reference names them where it covers `session needed`.
- [ ] The step 1, 2 and 3 cases in `tests/session_needed_index_test.rs` still pass.

**Check**: Run `cargo test --test session_needed_index_test` and see a case per verdict cause, the oversized and expired-clock facts, and the no-write rule pass; then in a scratch store run `koto next`, `koto session path-index status --json`, delete the index, run it again, and compare the verdicts and the index and lock bytes and mtimes.

**Dependencies**: Step 3

**Files**: `src/session/path_index.rs`, `src/cli/session.rs`, `src/cli/session_path_index.rs`, `tests/session_needed_index_test.rs`, `docs/guides/cli-usage.md`, `plugins/koto-skills/skills/koto-user/`

### Step 5: bucket walks of one call run concurrently, at most 8, with the same answer

**Goal**: The bucket walks `needed` makes for the running sessions under PATH overlap on scoped threads, at most 8 in flight, and fold back in name order, as the design's concurrency decision says, so the answer equals the serial walk's and a path with many running sessions no longer waits for them one after another. The index route, `path-index status` and the survey stay as they are; only the walk loop in `src/session/needed.rs` (the `Bucket::Reads` arm that calls `bucket::walk`) changes.

**Acceptance Criteria**:

- [ ] `needed()` collects one ordered record per session under PATH (a finished entry, or a pending walk), runs the pending walks on `std::thread::scope` with at most `MAX_CONCURRENT_WALKS = 8` workers, a constant that isn't configurable, and folds the records in their original order.
- [ ] With a fake reader that sleeps 100 ms per read and sixteen running sessions under PATH, the walks finish in under 400 ms and the reader sees a peak of exactly 8 reads in flight, never more.
- [ ] On a fixture where the first-sorted walk finishes last, the printed line, the exit code and the total request count equal the serial walk's.
- [ ] A walk that panics, a thread that can't be spawned, and a read that fails or times out each count as `Unchecked` for that session: the path stays needed, as serially.
- [ ] koto#501's per-walk limits (64 pointers, 16 members, 50 requests) still apply to each walk on its own.
- [ ] `--owner-ended`, `Bucket::None` and `Bucket::Unavailable` answer exactly as before.
- [ ] The existing cases in `tests/session_needed_test.rs`, `tests/session_needed_cloud_test.rs` and `tests/session_needed_index_test.rs` still pass.

**Check**: Run the new unit tests in `src/session/needed.rs` (or its test module): the sixteen-session timing and peak case, the first-sorted-finishes-last case, and the panic case. Then run `cargo test --test session_needed_cloud_test` and `cargo clippy --all-targets -- -D warnings`.

**Dependencies**: Step 4

**Files**: `src/session/needed.rs`, `src/session/needed/bucket.rs`, `src/session/continues_bucket.rs` (only if `BucketReads` needs `Sync`), `tests/session_needed_cloud_test.rs`

### Step 6: a probe shows needed answering twenty paths in under 2 s on a 9,500-session store, and the cloud walk in under 2 s with more than six running sessions

**Goal**: The measurement harness the design describes exists and is reproducible: an ignored-by-default probe builds a large store from a fixed seed and times `koto session needed` over twenty or more paths on the index route and on the exact fallback, and a cloud case on the fake S3 with a per-reply latency shows that the concurrent walks answer a path with more than six running sessions in under 2 s, with the same line and exit code as the serial walk. No production code changes.

**Acceptance Criteria**:

- [ ] `tests/needed_store_probe.rs`, `#[ignore]` like `tests/big_store_probe.rs`, builds a store of at least 9,500 sessions in a scratch directory through `KOTO_SESSIONS_BASE` and `KOTO_HOME` from a fixed seed, with terminal, cancelled and running sessions, anchors under a few hundred instance directories and some lineage links; the same seed builds the same store.
- [ ] The probe runs `koto session needed` on at least twenty paths with the index (after `koto session path-index rebuild`) and without it (index removed), prints each wall time, exit code and answer line and the load average, and asserts that the answers match path by path and that no index-route call prints a notice.
- [ ] On the index route the probe asserts every call answers in under 2 s.
- [ ] A cloud case on `tests/support/fake_s3.rs` with `set_latency` per reply and more than six running sessions under one path answers in under 2 s and prints the same line and exit code as with the walks forced serial (a test-only bound of 1, or the serial figure computed from the latency and request count).
- [ ] The probe's header says how to run it and what it measures; no figure from this host is hard-coded into the tests.
- [ ] The step 1 to 5 cases still pass, and `cargo clippy --all-targets -- -D warnings` is clean.

**Check**: Run `cargo test --release --test needed_store_probe -- --ignored --nocapture` and see twenty or more paths, matching answers and every index-route time under 2 s; run the cloud case and `cargo test --test session_needed_cloud_test`.

**Dependencies**: Step 5

**Files**: `tests/needed_store_probe.rs`, `tests/session_needed_cloud_test.rs`, `Cargo.toml` (only if the probe needs a `[[test]]` entry)

### Step 7: the removal gate's timeout is stated against the measured worst time

**Goal**: The design records what was measured and settles the removal gate's `before_remove` timeout at its current ten seconds, under a rule that separates the steady state from the rare case: the timeout must be at least three times the index route's worst `needed` time, and at least one and a half times the exact fallback's worst time. The index route is what the gate normally takes (worst 0.18 s, about 55 times under ten seconds); the fallback runs only while the index is missing or untrusted (worst 5.75 s, 1.7 times under), and a call that overruns the timeout keeps the instance and the next pass retries. Raising the timeout would make every pass wait longer on a slow host to cover a case that is already safe, so the workspace configuration doesn't change.

**Figures to record** (macOS, APFS, cloud backend, load averages as given):

- Generated store of 9,600 sessions (813 real session logs replicated eleven times), 61 to 66 instance paths. Before the index (koto 0.55.0): median 3.01 s, worst 9.29 s, load about 20. Index route after step 5: median 0.09 s, worst 0.18 s, no notice, load about 18; rebuild 12.65 s. Fallback with the index removed: median 3.24 s, worst 5.75 s, load about 20.5. Answers equal path by path across the three runs.
- Step 6's probe, 9,500 generated sessions, 24 paths, load 35 to 49: index route worst 0.49 s, fallback worst 5.19 s, rebuild 2.9 s, answers equal.
- Cloud probe, 12 running sessions at 100 ms per reply, 30 requests: 0.64 s concurrent against 3 s one after another.
- A cloud-backend store of 836 sessions with no index (so the fallback scan plus the walks), 66 instance paths plus one directory holding 45 sessions, load about 20: before, median 0.29 s, worst instance path 1.41 s, the 45-session directory 11.50 s; after, median 0.31 s, worst instance path 1.15 s, the 45-session directory 2.26 s.
- The gate: `[session.before_remove]` has `timeout = "10s"`, and a koto slower than the timeout keeps the instance.

**Acceptance Criteria**:

- [ ] `docs/designs/DESIGN-session-needed-path-index.md` gains a measured-results section with: the worst and median index-route time over at least twenty paths on the generated store, the worst fallback time on the same store, the index rebuild time, the cloud probe's concurrent and one-after-another figures, and the before and after figures for a cloud-backend instance's paths, each with its load average and session count. No figure names a host, a person or a workspace path.
- [ ] Decision 8 is rewritten to the rule above, replacing the single three-times rule: it states the verdict for each figure (the index route and the cloud walks hold the three-times bar of 3.33 s; the fallback holds the one-and-a-half-times bar of 6.67 s), says the timeout stays at ten seconds and the workspace configuration is unchanged, and says why: an overrun keeps the instance, and a longer timeout would slow every pass to cover a rare case that is already safe. Other places in the design that state the old rule or plan a workspace-configuration change follow it.
- [ ] The design's status line and its references to step 5's figures stay consistent with what was measured; nothing else in the design changes.
- [ ] `cargo test --test doc_names` passes.

**Check**: Read the design's results section and Decision 8 and see each figure with its verdict; run `cargo test --test doc_names`.

**Dependencies**: Step 6

**Files**: `docs/designs/DESIGN-session-needed-path-index.md`

## Implementation Sequence

The steps run in order. Steps 2, 3 and 5 depend only on step 1 and on each other as the dependencies say, so 5 can proceed beside 2 and 3; step 6 waits for all of them. The plan's owner details step 3 after step 2's work reaches its terminal, and each later step the same way, in a commit that touches only this file.
