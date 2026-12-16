---
schema: plan/v1
status: Active
execution_mode: coordinated
split_mode_source: flag
split_rationale: |
  Hard Constraint. The first two units land in other repositories (dot-niwa
  and shirabe) and must be merged before koto refuses a wrong-store process,
  so the work can't be one pull request. koto splits once more on
  Incremental Value: the configuration fix is useful and safe on its own and
  merges first.
tracking_level: none
upstream: docs/designs/DESIGN-koto-cloud-write-integrity.md
milestone: "koto cloud write integrity"
issue_count: 9
---

# PLAN: koto cloud write integrity

## Status

Active

No issues are filed for this plan. Its work items are the outlines below.

## Scope Summary

Make every cloud write in koto either confirmed by the bucket or reported as
owed with a non-zero exit, refuse a write from a process whose store isn't the
session's, and remove a host's copy of a session only after the bucket is
confirmed. The plan covers the caller changes in two other repositories that
have to land first, the koto changes, the skills and reference pages, and the
release.

What was found, and how each finding was shown, is in the design's Context
and in the requirements' Problem Statement. On koto v0.50.0 a cloud-origin
session ticked by a process that had resolved the local backend ran to its
last state with exit 0 and no warning, and the local copy was then removed;
that run was reproduced. Units 4 and 8 close it. Each unit's Context says
what was reproduced, what was read in the code, and what was inferred.

## Decomposition Strategy

Horizontal decomposition, one unit per build phase of the design, with the
design's first phase split by repository and the release split from the
skills.

The order follows from four of the design's decisions:

- The store check sits in the storage layer and compares the resolved store
  with the header. A configuration bug that resets the backend when a project
  file has a `[session]` table would make that check refuse correct
  processes, so the configuration fix (unit 3) comes before the guard
  (unit 4).
- A command can only fail with an exact list of what is owed if that list
  exists. The owed record and typed failures (unit 5) therefore land before
  anything exits differently (unit 6), and unit 5 changes no exit status.
- An overridden or offline write is an owed write, so the two flags ship with
  the failing command (unit 6), not with the guard.
- A release that fails a tick but still removes the local copy first could
  delete a record the bucket doesn't match. Units 4 to 9 therefore land in
  koto as one pull request (group `integrity`), so no release can carry part
  of them, and that pull request merges only after the caller changes in
  units 1 and 2 have merged. No release hold is needed.

The plan runs coordinated: one pull request per node, in merge order, behind
a coordination pull request that merges last. The nodes are dot-niwa
(unit 1), shirabe (unit 2), koto `config` (unit 3) and koto `integrity`
(units 4 to 9). A release gate follows the `integrity` node.

Every koto unit from 3 on, except unit 5 and the documentation, changes what
a running koto does. Each lands with its tests, changes the tests that pinned
the old behaviour in the same pull request, and states the before and after
in its description. Every test and reproduction uses the in-process fake
bucket and a scratch home; none points at a real bucket or at the host's own
koto home.

Units 1, 2 and 3 have no dependency and can start at once. Unit 4 waits on
all three, which puts the `integrity` node after every other node.

## Issue Outlines

### Issue 1: fix(hooks): pass the session store settings to the reclaim and before-remove hooks, and stop discarding koto's exit

**Repo**: tsukumogami/dot-niwa

**Group**: default

**Goal**: The workspace's reclaim and before-remove hooks run koto with the same store settings as the session they act on, and the reclaim hook reports a koto failure instead of swallowing it. Credentials reach the hook's koto through its own config file, not through the hook's environment list.

**Context**: Read in the workspace configuration: `[session.on_reap]` and `[session.before_remove]` both declare `env = ["KOTO_HOME"]`, so on a cloud workspace the koto they start resolves the local backend. The reclaim hook runs `koto session anchor close`, a write, and follows it with `;` and a trailing `|| true`, so koto's exit status never reaches niwa: a refusal there would be invisible. The before-remove hook runs `koto session needed`, which is read-only but answers from the wrong store, and niwa removes a worktree on its answer. Both declarations are in this repository; nothing in niwa needs to change. niwa refuses credential-shaped names in these lists by design, so the lists carry settings only. Repository: `tsukumogami/dot-niwa`.

**Acceptance Criteria**:
- [ ] `[session.on_reap]` and `[session.before_remove]` list `KOTO_HOME` and the non-credential session backend settings (`KOTO_SESSION_BACKEND`, `KOTO_SESSION_CLOUD_BUCKET`, `KOTO_SESSION_CLOUD_ENDPOINT`, `KOTO_SESSION_CLOUD_REGION`, `KOTO_SESSION_CLOUD_PATH_STYLE`, `KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS`, `KOTO_SESSION_CLOUD_MARKER_RETAIN_DAYS`; koto defines them in `src/config/session_env.rs`) among the variables they receive. They list no credential-shaped name: niwa refuses a name ending `_KEY` or starting `AWS_` in these lists when it loads the workspace configuration, so the key pair comes from koto's config file, which the hook reaches through `HOME` or `KOTO_HOME`.
- [ ] A test runs each of the two hooks with those variables exported, and the koto process the hook starts sees all of them unchanged; the workspace configuration still loads under niwa.
- [ ] With a stub koto that exits 3 from `koto session anchor close` and prints an error object, the reclaim hook's exit status is non-zero and its output carries the object's `code`; the rest of the hook's command still runs.
- [ ] With none of those variables exported, each hook runs the same koto command line as today, and the before-remove hook returns the same exit status as today.
- [ ] No credential value appears in the hook's own output or log lines; the test asserts this on a run with a marker value in the secret key variable.
- [ ] Both hooks pass their existing tests against koto v0.50.0, so the change can merge before any koto change does.

**Dependencies**: None

**Type**: code
**Complexity**: testable

### Issue 2: fix(koto-callers): keep the store settings on launched koto and read error codes, not message text

**Repo**: tsukumogami/shirabe

**Group**: default

**Goal**: shirabe's tick-launch policy check and its test guard stop stripping `KOTO_SESSION_*` from a child koto unless they also give that child its own koto home, and the two call sites that decide by koto's message text decide by the `code` field instead.

**Context**: Read by code during the exploration: the launch policy check and the test guard remove `KOTO_SESSION_*`, which turns the child into a local-backend process acting on cloud sessions; `core_flush_window` and the Rust `not_found()` helper match koto's English message. The last criterion is an addition to the design, from an inference that wasn't reproduced: the eval runner isolates koto by `HOME` alone, so a shell exporting cloud settings could send eval sessions to a real bucket. If reading the runner shows it already clears the settings, the criterion is met by a test that says so. Repository: `tsukumogami/shirabe`.

**Acceptance Criteria**:
- [ ] A test launches a child koto under the launch policy with the cloud backend configured and finds either the parent's `KOTO_SESSION_*` variables and AWS credential pair unchanged in the child's environment or a koto home different from the parent's; the same test holds for the test guard.
- [ ] A test feeds `core_flush_window` and `not_found()` a koto error object each, and the branch taken follows the `code` when the message text is altered and changes when the `code` is altered.
- [ ] A wrapper that stops on a non-zero koto exit prints koto's `code` and `owed` list when the object has them; a test feeds it a `push_owed` object.
- [ ] All of the above pass against koto v0.50.0.
- [ ] Addition: a test exports a cloud endpoint in the shell that starts the eval runner and sees no request reach it.

**Dependencies**: None

**Type**: code
**Complexity**: testable

### Issue 3: fix(config): keep the configured backend across layers, name a missing bucket, and pull onto a fresh host

**Repo**: tsukumogami/koto

**Group**: config

**Goal**: A cloud configuration resolves to the cloud backend in every layer order, a cloud backend with no bucket is refused by name instead of using a default bucket, a pull onto a host that never held the session succeeds, and the help text stops saying the cloud backend can't continue a session.

**Context**: Read by code: a project `[session]` table with no `backend` key resets an earlier layer's backend (koto#370); `create_bucket` falls back to a bucket named `koto-sessions`; `sync_pull_state_held` never creates the session directory (koto#647, confirmed by reading, not reproduced on a fresh host); the help text for `--continues` is stale (koto#681, whose claim that the command refuses was checked and doesn't hold). The missing-bucket refusal reaches reads as well as writes, and this unit may be released before the caller changes: a process that today has the cloud backend from a file and no bucket is already writing to a bucket nobody chose. Behaviour-changing; the pull request states the before and after for each of the four. Repository: `tsukumogami/koto`.

**Acceptance Criteria**:
- [ ] With `cloud` set at user level and a trusted project file whose `[session]` table has no `backend` key, `koto config get session.backend` prints `cloud` and a new session's header names the bucket; the test fails on v0.50.0.
- [ ] With the cloud backend selected and no bucket set, `koto init`, `koto next` and `koto status` each exits 3 with one JSON object on stdout whose `code` is `cloud_bucket_unset`, `applied` false and the name of the bucket setting, and the fake bucket counts zero requests. The same three commands on a session with a `local` header fail the same way.
- [ ] `docs/reference/error-codes.md` has a row for `cloud_bucket_unset` with a meaning and a next step.
- [ ] On a scratch home with no directory for a session the fake bucket holds, the first command that pulls it exits 0 and the local log is byte-identical to the bucket's; the test fails on v0.50.0.
- [ ] `koto session link --help` and `koto init --help` no longer say the cloud backend can't continue a session.
- [ ] The pull request updates the three koto skills for what it changes, or its description names the gap that the skills unit closes.
- [ ] `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check` and `cargo test --test doc_names` pass.

**Dependencies**: None

**Type**: code
**Complexity**: testable

### Issue 4: feat(session): refuse a write when the process's store isn't the session's

**Repo**: tsukumogami/koto

**Group**: integrity

**Goal**: Every command that would change an existing session compares the store the process resolved with the store recorded in the session's header and refuses on a mismatch before anything is written or sent; `koto status` says when the copy it reads is local-only.

**Context**: Reproduced on v0.50.0 with a scratch home and an endpoint that refuses connections: after `koto config unset --user session.backend`, `koto next` on a cloud-origin session ran to its last state with exit 0 and no warning, and the local copy was then removed (koto#671). The design puts the check in the storage layer (`append_under_lock` and the backend's mutating methods) so a verb added later inherits it, with a CLI pre-check only so the refusal is early and well formed. A `local` header is allowed whatever the process resolved. Depends on the configuration fix, because the layer-merge bug would otherwise produce false mismatches. No override flag ships in this unit, so from its merge until the failing-command unit a mismatch has no way through. Since the configuration fix (koto#973), a process that resolves the cloud backend with no bucket set refuses with `cloud_bucket_unset` when it resolves its settings, before any store comparison, and `tests/config_cloud_fixes_test.rs` covers that; this unit doesn't change it. In these criteria "the cloud settings removed" and "absent" mean the backend is unset as well, so the process resolves the local store, and "as on v0.50.0" means as on the default branch once the configuration fix has merged, which differs from v0.50.0 only where that fix changed it. Behaviour-changing. Repository: `tsukumogami/koto`.

**Acceptance Criteria**:
- [ ] A cloud session is created against the fake bucket and the cloud settings are then removed from the process's environment. `koto next` with evidence exits 3 with one JSON object on stdout whose `code` is `store_mismatch`, `applied` false, and both the recorded and the resolved store; the session directory is byte-identical before and after; the recorded bucket and any second bucket count zero requests.
- [ ] The same result where the process resolved a cloud backend pointing at a second fake bucket, where a project configuration file names the local backend, and where `KOTO_HOME` forces a local root. One test per cause.
- [ ] In the first of those processes each of these is refused the same way, with the session directory byte-identical and zero requests: `koto context add`, `koto context remove`, `koto rewind`, `koto cancel`, `koto session update`, `koto session cleanup`, `koto session prune`, `koto request`, and one command from each of the anchor, pin and link families. The verb list is generated from the clap tree with an explicit list of read-only verbs, so a verb added later fails the test until it is classified.
- [ ] A test calls the append path with a mismatched store context and no CLI in front of it, and another calls a backend mutator (cleanup) the same way; both are refused.
- [ ] In the mismatched process `koto status`, `koto context get` and `koto context list` exit 0 and leave the session directory byte-identical. `koto status` carries a `store` object with `recorded`, `resolved` and `local_only` true; on a matching store and on a `local`-header session the object is absent. The other two print what they print on v0.50.0.
- [ ] A session whose header is `local` under a process that resolved the cloud backend, a header with no store recorded, a matching store, and `koto init` creating a new session all produce the stdout and exit status of v0.50.0; `koto init` attaching to an existing session keeps its `origin_mismatch` refusal.
- [ ] For a session with a `local` header, `koto init`, `koto next` with evidence, `koto context add`, `koto session cleanup` and `koto status` produce the stdout and exit status they produce on v0.50.0, once with the cloud settings complete and once with them absent.
- [ ] A test records as a constant the requests, by method and key, that a successful `koto next` with evidence makes on v0.50.0 and asserts a tick on a matching store makes the same. Later units may lower the count, never raise it.
- [ ] No refusal object contains a credential or a query string, and none names a flag as a next step.
- [ ] `docs/reference/error-codes.md` has a row for `store_mismatch` with a meaning and a next step.
- [ ] The pull request updates the three koto skills for what it changes, or its description names the gap that the skills unit closes.
- [ ] `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check` and `cargo test --test doc_names` pass.

**Dependencies**: Blocked by <<ISSUE:1>>, <<ISSUE:2>>, <<ISSUE:3>>

**Type**: code
**Complexity**: critical

### Issue 5: feat(session): record exactly what the bucket is owed and return typed push failures

**Repo**: tsukumogami/koto

**Group**: integrity

**Goal**: Each session keeps one strict record of the object classes the bucket hasn't confirmed, written before the push is attempted, and the push functions return a typed failure that says whether the bucket was unreachable, rejected the credentials, or holds a conflicting log, instead of printing a warning and returning success.

**Context**: Read by code: owed state today is a strict record for context keys only, a flag for the summary and a best-effort stamp; nothing records an owed template or version record, and `push_state_after_write` prints `error: cloud sync:` and returns Ok. This unit makes the information exist and changes no command's exit status; the next unit acts on it. The design names pins among the optional objects without giving them a class; this unit records them under `pointers`, or updates the design's class list in the same pull request if it chooses another. The store check landed before this unit (`src/session/store_context.rs`, `src/cli/store_guard.rs`): a write whose process resolved another store is refused before the backend is reached, so the failure-injection tests here run in a process whose store matches the session's. Repository: `tsukumogami/koto`.

**Acceptance Criteria**:
- [ ] For each of the state log, the template, a context key, the context manifest and the version record: with that object's PUT failing on the fake bucket, `owed()` lists that class, and lists `version_record` beside it whenever a required class other than the version record is listed; in a run where the same request succeeds, `owed()` is empty afterwards. One test per class.
- [ ] With the template PUT failing and every other write succeeding, `owed()` returns the template and the version record and nothing else.
- [ ] A process killed after the local write is applied and before any request is sent leaves the class listed: a test applies a write through the backend with the push step replaced by an abort and reads the record from a new process.
- [ ] An owed record that can't be parsed makes `owed()` return every required class; a test corrupts the file.
- [ ] With only the summary PUT failing, `owed()` lists `summary` and no required class; a failed pin, pointer or name-index write is listed under an optional class.
- [ ] After a full successful push the fake bucket holds no object named `cloud-owed.json`, and a pull or an import of a session never writes one.
- [ ] `push_state_after_write`, `init_state_file`, `push_template`, `finalize_version_after_push` and `flush_batch` return a failure whose reason is `unreachable` for a refused connection, a timeout and a TLS failure, `credentials_rejected` for a 403, and, for the conditional state-log PUT only, a conflict for a 412; a test beside each function asserts the variants that function can return.
- [ ] A session written by v0.50.0 with an existing `cloud-ctx-owed.json` reports those keys as owed through `owed()`.
- [ ] Callers keep discarding the typed failure until the failing-command unit, so every command's stdout and exit status are unchanged by this unit; the existing suite passes without edits to its exit-status assertions.
- [ ] `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check` and `cargo test --test doc_names` pass.

**Dependencies**: None

**Type**: code
**Complexity**: testable

### Issue 6: feat(cli): fail a command whose push isn't confirmed, settle what is owed first, and add the two exception flags

**Repo**: tsukumogami/koto

**Group**: integrity

**Goal**: A writing command on a cloud session pushes before it prints, exits 3 with what is still owed when the bucket doesn't confirm, pushes anything an earlier command left owed before applying its own write, and accepts `--offline` and `--allow-store-mismatch` as the only ways to get exit 0 from an unconfirmed write.

**Context**: Reproduced on v0.50.0 against an endpoint that refuses connections: `koto init` exits 0 with six warnings and nothing in the bucket; `koto next --with-data` exits 0 with nothing pushed; `koto session flush` prints `"flushed":false` and exits 0 (koto#672, koto#378). The exit hook can't change the exit status, so the flush moves into the command path ahead of the print. The owner chose this behaviour on 2026-12-14: fail and keep it owed. koto doesn't deduplicate evidence: a failed tick has been applied locally, and the same evidence sent again is evaluated against the state the tick reached. This is the unit that changes the exit contract of `koto next`; the callers in the first two units must be merged before a release contains it. The store check that landed with the refusal unit left two things to this unit: an anchor records no store in its header, so `koto session anchor` verbs still pass from a process on another store, and `koto session prune` is refused outright when any candidate is on another store. The owed record unit landed `src/session/owed.rs` (`owed()` over `cloud-owed.json`, with the older `cloud-ctx-owed.json` and the summary flag folded in) and a typed `PushFailure` with its reason in `src/session/cloud.rs`; every caller still discards it, and this unit is where they stop. The backend trait's `init_state_file` returns no typed failure: use `init_state_file_pushed` or change the trait. A record that can't be parsed owes every required class except the per-key `context` class, which has no key list to give, so settling a damaged record pushes every context key. A write the local backend refuses after the record was marked leaves `state_log` owed, which the settle-first path must push or report. `pointers` holds pin records only; the continues pointer keeps its own owed handling. This unit makes `koto session anchor open` record the store the process resolved, as `koto init` does, and makes `--allow-store-mismatch` the way through for prune, the shared compare path and the exception record. Behaviour-changing. Repository: `tsukumogami/koto`.

**Acceptance Criteria**:
- [ ] An anchor opened by a process on the cloud store records that store in its header; `koto session anchor close` on it from a process that resolved the local store exits 3 with `store_mismatch` and changes nothing, and the test that recorded the anchor's store by hand no longer needs to.
- [ ] `koto session prune` with `--allow-store-mismatch` judges a candidate on another store by the same retention rule as any other, and records the exception as the other overridden writes do.
- [ ] In the criteria below an `owed` list "holding exactly" some classes means its required classes are exactly those; optional classes may be listed beside them.
- [ ] With every write to the fake bucket failing, `koto init` exits 3 with one JSON object on stdout whose `code` is `push_owed`, `applied` true, the initial state, a `push_command`, and an `owed` list naming exactly the state log, the template and the version record.
- [ ] With the state-log write failing, each of `koto next` with evidence, `koto rewind`, `koto cancel`, a decision record and an override record exits 3 with one JSON object on stdout whose `code` is `push_owed`, `applied` true, the `state` the local log is in, a `push_command`, and an `owed` list holding exactly the state log and the version record. The local write is durable.
- [ ] With context object writes failing, `koto context add` and `koto context remove` fail with `push_owed` and an `owed` list holding exactly the context key, the context manifest and the version record.
- [ ] With the template write failing and every other write succeeding, `koto init` fails and the `owed` list holds the template and the version record and nothing else.
- [ ] `koto next` with evidence against a bucket refusing connections fails with `push_owed` and `reason` `unreachable`; against a bucket answering 403, with `push_owed` and `reason` `credentials_rejected`; with another host's write already in the bucket's log, with `code` `session_conflict`.
- [ ] After a failed tick and with the bucket restored, `koto session flush` exits 0 and the bucket's log equals the local log; `koto next` with no evidence then returns the directive of the state the failed tick reached; a second `koto next` carrying the same evidence is evaluated against that reached state, not the state before it.
- [ ] After a failed tick, in a new process and with the bucket restored, a further `koto next` with evidence exits 0 and the bucket's log equals the local log and holds both transitions. With the bucket still failing it fails with `push_owed` and `applied` false, and the local log is unchanged by it.
- [ ] After a failed tick another host advances the bucket's copy; a further `koto next` with evidence fails with `session_conflict` and `applied` false, and its object names `koto session resolve`.
- [ ] With the bucket still failing, `koto session flush` fails with `push_owed` and lists what remains owed. It exits 3 while any class, required or optional, is owed, and exits 0 with `"flushed": false` when nothing was.
- [ ] After a failed tick `koto status` exits 0, lists the owed objects, and the fake bucket counts no write request from it.
- [ ] With only the summary write failing, `koto next` exits 0, `koto status` lists the summary as owed, a following `koto next` exits 0, and `koto session flush` leaves nothing owed.
- [ ] With the bucket reachable, `koto --offline next` with evidence exits 0, marks the write as local, lists it as owed, appends a `store_exception_recorded` event with `kind` `offline`, and the fake bucket counts zero requests. `koto --offline init` with the bucket failing exits 0, creates the session locally with everything owed, and sends no request, the existence check included.
- [ ] After two offline ticks a normal `koto next` with evidence and the bucket reachable exits 0 and the bucket's log equals the local log. After an offline tick and another host advancing the bucket, the next normal writing command fails with `session_conflict`, and `koto session resolve` then settles it.
- [ ] On a mismatched store, `koto --allow-store-mismatch next` with evidence exits 0, reports the override and lists the write as owed, appends a `store_exception_recorded` event with `kind` `store_mismatch` whose payload carries the recorded and the resolved store, and no bucket receives a request. `koto --offline next` alone on the same mismatched store fails with `store_mismatch`.
- [ ] With either flag named in a configuration file and in an environment variable but absent from the command line, the command fails as it does without the flag (`push_owed` against a failing bucket, `store_mismatch` on a mismatched store).
- [ ] Either flag on a read-only command, `koto session cleanup`, `koto session prune`, `koto session flush` or `koto session resolve` exits 2 as a usage error and leaves the local copy and the bucket's copy in place.
- [ ] A last tick whose state-log push failed fails with `push_owed`, leaves the local copy in place and sends no delete.
- [ ] A successful `koto next` with evidence makes no more requests than the v0.50.0 constant recorded with the store guard; with every request failing it makes no more than twice that.
- [ ] `koto-session-reader` reads a log holding `store_exception_recorded` as a known event type, and `docs/reference/session-feed.md` documents it.
- [ ] `docs/reference/error-codes.md` has rows for `push_owed` and `session_conflict` with a meaning and a next step.
- [ ] The `push_owed`, `session_conflict` and `store_mismatch` objects are checked for credential-shaped strings on a 403, a timeout, a TLS failure, a name-resolution failure and an endpoint URL that contains credentials, and none of them names either flag as a next step.
- [ ] The tests that asserted exit 0 with a warning (`tests/cloud_context_batch_test.rs`, `tests/cloud_name_index_test.rs`, `tests/session_migration_test.rs`, and the `*_non_fatal_*` and `*_tolerates_*` unit tests in `src/session/cloud.rs`) assert the new result in the same pull request; no test is behind a feature flag, and none asserts exit 0 from a writing command whose required object failed to reach the bucket without one of the two flags.
- [ ] The pull request updates the three koto skills for what it changes, or its description names the gap that the skills unit closes.
- [ ] `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check` and `cargo test --test doc_names` pass.

**Dependencies**: Blocked by <<ISSUE:4>>, <<ISSUE:5>>

**Type**: code
**Complexity**: critical

### Issue 7: fix(session): make the version record's update atomic on one host and honest about the bucket

**Repo**: tsukumogami/koto

**Group**: integrity

**Goal**: Two commands on the same session and host can no longer lose a version increment, a bucket whose version can't be read is treated as unknown instead of absent, and the local record is marked synced only after the bucket confirmed.

**Context**: Read by code: the read-increment-save of `version.json` is unlocked; `fetch_remote_version` turns any failure into "no remote version"; `finalize_version_after_push` runs after a failed key push; the local file is saved as synced before the PUT (koto#672, koto#691). The failing-command unit landed the codes `push_owed` and `session_conflict` (exit 3) through `src/cli/write_contract.rs` (`push_object`, `conflict_from`) and the per-process push state in `src/session/store_context.rs`; a writing command settles what is owed before it writes, and `koto status` lists the owed record without writing. Use those paths for this unit's failures rather than adding new ones. The owed record unit keeps a tick's batch open when its `version.json` PUT fails, so the record then lists `state_log` and `version_record` together; the second criterion's `owed` list holding the version record is met with that pair. `koto session flush` exits 3 while an optional class is still owed. Which interleaving produces koto#691 wasn't reproduced; the concurrency test below is the evidence for it. Behaviour-changing. Repository: `tsukumogami/koto`.

**Acceptance Criteria**:
- [ ] Twenty concurrent `koto context add` commands on one host and one session against the fake bucket all exit 0, a following `koto next` exits 0, the bucket holds twenty keys and its version equals the local one; the test fails on v0.50.0.
- [ ] With only the version record write failing, `koto next` with evidence fails with `push_owed`, the `owed` list holds the version record, and this host's version record is not marked synced; the next command with the bucket restored pushes it and exits 0 without a conflict.
- [ ] With a context object write failing, this host's version record is not marked synced.
- [ ] With reads of the bucket's version record failing and writes succeeding, `koto next` with evidence fails with `push_owed`, `reason` `unreachable` and `applied` true, the local write is in the log, and the fake bucket counts no write request from the command. With the read answering 404 the command proceeds as a first push.
- [ ] With the bucket's version ahead of this host's and not derived from it, a writing command fails with `session_conflict` and `applied` false: the check runs before the local write.
- [ ] With the migration-marker listing failing, a writing command sends no write and fails with `push_owed`.
- [ ] A second process waiting on the version lock longer than the bounded wait fails as locked and exits; it doesn't hang.
- [ ] A successful `koto next` with evidence makes no more requests than the v0.50.0 constant.
- [ ] The pull request updates the three koto skills for what it changes, or its description names the gap that the skills unit closes.
- [ ] `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check` and `cargo test --test doc_names` pass.

**Dependencies**: Blocked by <<ISSUE:6>>

**Type**: code
**Complexity**: critical

### Issue 8: fix(session): confirm the bucket before removing a local copy, and never read a failed check as absent

**Repo**: tsukumogami/koto

**Group**: integrity

**Goal**: `koto session cleanup`, `koto session prune` and the cleanup after a last tick remove this host's copy only after nothing was owed and the bucket's delete succeeded; `koto init` and `koto session start` refuse when the existence check can't finish; `koto session resolve`, `koto session rebind` and a rename report the objects they couldn't move.

**Context**: Read by code: `CloudBackend::cleanup` removes the local copy first and warns on a failed bucket delete, and the last tick takes the same path, which is how the reproduced run lost its finished record and left the bucket holding an unfinished one; `s3_session_exists` reads any failure as absent (koto#667); prune's remote delete skips the ownership check (koto#473); `force_pull_session` skips failed GETs, `relocate`'s result is dropped, and two callers discard cleanup errors. The earlier units landed what this one builds on: the owed record (`src/session/owed.rs`, whose `owed()` gives the first and third criteria their "nothing owed" test), the `push_owed` and `session_conflict` objects in `src/cli/write_contract.rs`, the per-process push state in `src/session/store_context.rs`, and an atomic, locked `version.json` update in `src/session/version.rs`. `koto session prune` already accepts `--allow-store-mismatch` and refuses `--offline`; keep that, and add `removal_unconfirmed` and `session_lookup_failed` through the same object builders. Tests that need a local save or a bucket request to fail use the fake bucket's fault switches and the debug-only save switch the version-record unit added, not file permissions. Not verified by reproduction: whether a fresh `koto init` after a failed check replaces an existing log, and which prefix prune deletes after a same-host import; the first and fifth criteria settle both. Behaviour-changing. Repository: `tsukumogami/koto`.

**Acceptance Criteria**:
- [ ] With listing and existence requests failing on the fake bucket, `koto init` and `koto session start` each exits 3 with one JSON object on stdout whose `code` is `session_lookup_failed` and a reason; no session directory exists afterwards and the bucket's objects for that name are unchanged. With the bucket holding the name and reachable, `koto init` replies as it does on v0.50.0. `koto --offline init` still sends no request and exits 0.
- [ ] A last tick with every required object confirmed and the bucket's delete succeeding exits 0, and the bucket's delete is sent before the local copy is removed (a test pins the order). With the push confirmed and the delete failing it exits 0, reports `retention.retained` true with a reason, and leaves the local copy in place.
- [ ] `koto session cleanup` with the bucket's delete succeeding exits 0 and removes the local copy; with the delete failing it exits 3 with one JSON object on stdout whose `code` is `removal_unconfirmed`, `applied` false, and leaves the local copy in place; with a required class owed it refuses the same way before sending a delete.
- [ ] The same three cases hold for `koto session prune`, which in the succeeding case also removes the bucket objects the copy's record names.
- [ ] A session is imported into a second workspace on the same host. `koto session prune` run in the first workspace leaves the second workspace's session directory and every bucket object its record names in place; a test pins the prefix of every DELETE.
- [ ] The two callers that discarded a cleanup error (`src/cli/batch.rs`, `src/cli/init_entry.rs`) surface it: with the bucket's delete failing, each path's command reports the session as kept and doesn't report it removed.
- [ ] `koto session resolve --keep remote` with one object's fetch failing exits 3 and names the object. `koto session rebind` with one object's write failing exits 3 and names the object. `koto rewind` on a renamed session with one object's move failing exits 3 with `push_owed` and names the object.
- [ ] `docs/reference/error-codes.md` has rows for `removal_unconfirmed` and `session_lookup_failed` with a meaning and a next step, and neither object names a flag as a next step.
- [ ] The pull request updates the three koto skills for what it changes, or its description names the gap that the skills unit closes.
- [ ] `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check` and `cargo test --test doc_names` pass.

**Dependencies**: Blocked by <<ISSUE:6>>

**Type**: code
**Complexity**: critical

### Issue 9: docs(skills): teach the codes, the flush-then-retry recovery and the two flags

**Repo**: tsukumogami/koto

**Group**: integrity

**Goal**: The three koto skills and the reference pages describe the new exit-3 codes and how to recover from each, and a test keeps the error-code reference complete.

**Context**: The skills drift silently when koto changes. Agents are koto's main callers, so the skills present `--offline` and `--allow-store-mismatch` as choices a person makes, never as the way out of an exit 3. This unit closes whatever gaps the earlier units' pull requests named. The earlier units updated `koto-user`'s error-handling reference as they went and left `koto-author` and `koto-adhoc` unchanged; this unit owns the rest. Behaviours the skills must now describe: a writing command settles what is owed before it writes; `koto status` lists the owed record without writing; `koto session flush` exits 3 while an optional class is still owed; `koto session prune` accepts `--allow-store-mismatch` and refuses `--offline`; `koto session cleanup` of a name the bucket can't list exits 3; a `push_owed` from `koto session rebind` doesn't carry the from and to names; and `koto rewind` names only the first child with objects it couldn't move. The removal unit added two `reason` values, `copy_unreadable` and `check_failed`, which are reasons inside the six codes, not new codes. The skill evals need model access the step agents haven't had: if `scripts/run-evals.sh` can't run, write the new eval and leave the results table for the owning session, which runs the evals before the pull request opens. Repository: `tsukumogami/koto`.

**Acceptance Criteria**:
- [ ] A search of `koto-user`, `koto-author` and `koto-adhoc` finds `store_mismatch`, `cloud_bucket_unset`, `push_owed`, `session_conflict`, `removal_unconfirmed` and `session_lookup_failed` with the recovery for each, both option names (`--offline`, `--allow-store-mismatch`), and the sequence `koto session flush` then `koto next`.
- [ ] No skill tells an agent to add either flag after an exit 3; each says the flags are a person's decision.
- [ ] `koto-user`'s evals include one where a tick fails with `push_owed`, graded on the agent running `koto session flush` and then `koto next` without evidence. `scripts/run-evals.sh --all` comes back fully graded and the results table is in the pull request description.
- [ ] A test collects every `code` the tests of the earlier units produce and finds each in `docs/reference/error-codes.md` with a non-empty meaning and a non-empty next step; it also asserts the six codes above are six different values and that every failing case other than the exit-2 usage error asserts exit status 3.
- [ ] `docs/guides/cloud-sync-setup.md` describes the refusal on a wrong store, the owed record and `koto session flush`, and no longer says bucket failures are non-fatal.
- [ ] A draft of the release notes is in the pull request description: what changes for a caller that treats exit 0 as pushed, the six codes, and the two flags.
- [ ] `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check` and `cargo test --test doc_names` pass.

**Dependencies**: Blocked by <<ISSUE:7>>, <<ISSUE:8>>

**Type**: docs
**Complexity**: testable

### Gate: koto-release

**After**: Issue 9

**Condition**: a koto release whose tag points at a commit containing the `integrity` pull request's merge commit is published, tagged after the dot-niwa and shirabe pull requests merged, with release notes carrying the text drafted in unit 9. On the released binary, in a scratch home against a throwaway local endpoint, the exploration's reproduction (a cloud-origin session ticked by a local-backend process) is refused with `store_mismatch` and its local copy is intact. koto#671, koto#672, koto#691, koto#667, koto#647, koto#473, koto#370, koto#378, koto#681 and koto#657 are each re-checked against it and closed with a one-line comment naming the pull request that fixed them, or left open with what remains.

## Dependency Graph

```mermaid
graph TD
    I1["1: hooks carry store settings (dot-niwa)"]
    I2["2: launched koto keeps settings (shirabe)"]
    I3["3: configuration fixes, fresh-host pull"]
    I4["4: store guard"]
    I5["5: owed record, typed failures"]
    I6["6: failing command, settle first, flags"]
    I7["7: version record"]
    I8["8: checks and removal"]
    I9["9: skills and reference"]
    G1(["gate: koto release"])

    I1 --> I4
    I2 --> I4
    I3 --> I4
    I4 --> I6
    I5 --> I6
    I6 --> I7
    I6 --> I8
    I7 --> I9
    I8 --> I9
    I9 --> G1

    classDef done fill:#c8e6c9
    classDef ready fill:#bbdefb
    classDef blocked fill:#fff9c4

    class I1,I2,I3 ready
    class I4,I6,I7,I8,I9 blocked
```

**Legend**: Green = done, Blue = ready, Yellow = blocked

## Implementation Sequence

The run works node by node in merge order. dot-niwa (unit 1), shirabe
(unit 2) and koto `config` (unit 3) have no predecessor. The koto
`integrity` node (units 4 to 9, one pull request) starts once all three have
merged, and builds its units in order: 4 and 5, then 6, then 7 and 8, then 9.
Unit 6 is the largest: it changes the exit status of `koto next`.

The `koto-release` gate follows the `integrity` merge: the release is cut,
the reproduction re-run on the released binary, and the issues this work
answers re-checked and closed. The coordination pull request merges last.
