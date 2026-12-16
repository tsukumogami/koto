---
schema: plan/v2
status: Active
execution_mode: single-pr
split_mode_source: none
tracking_level: none
upstream: docs/designs/DESIGN-koto-recipe-required-check.md
milestone: "CI checks that can't pass without running"
step_count: 2
---

# PLAN: koto-recipe-required-check

## Status

Active

## Scope Summary

Make the distributed-recipe CI step fail closed, with `tsuku validate --strict` behind a validator self-check, and move the `validate` aggregate rule into a tested script that accepts only success, apart from a draft pull request's skipped cloud integration job, which it names as exempt. Only CI workflow files, CI helper scripts and docs change. The retried tool installs that go through `./.github/actions/ci-download` stay as they are.

## Decomposition Strategy

Walking skeleton. Step 1 runs the recipe step's pull-request path end to end, from the static-checks entry through `scripts/ci/tsuku-distributed-install.sh` to the real tsuku validator, on the recipe in the tree, and shows a broken recipe turning it red with the recipe named. Step 2 adds the second behaviour on the same CI path: the `validate` check passes only when every job it needs succeeded, through `scripts/ci/check-needs.sh`, its test in static-checks, and the `validate` job calling it.

## Steps

### Step 1: A broken recipe turns the recipe step red and names the recipe

**Goal**: The pull-request path of `scripts/ci/tsuku-distributed-install.sh`, run the way the static-checks entry runs it (`SUITE_EVENT=pr`), fails closed on a broken recipe. It checks that `tsuku` is on PATH and that `.tsuku-recipes/koto.toml` exists, self-checks the validator on a temporary non-TOML file outside the work tree, then runs `tsuku validate --strict .tsuku-recipes/koto.toml` with no fallback. The integration this step crosses is the static-checks entry, then the script, then the real tsuku validator, and the input is the recipe in the tree.

**Acceptance Criteria**:

- [ ] With the real recipe unchanged and tsuku 0.15.2 or later on PATH, `SUITE_EVENT=pr bash scripts/ci/tsuku-distributed-install.sh` exits 0, and `git status --porcelain` is empty afterwards.
- [ ] With the recipe replaced by the single line `this is not a recipe`, the same run exits non-zero and its output contains `.tsuku-recipes/koto.toml`.
- [ ] With the recipe deleted, the same run exits non-zero and its output contains `.tsuku-recipes/koto.toml`.
- [ ] With no `tsuku` on PATH, the same run exits non-zero and its output contains `.tsuku-recipes/koto.toml`, not only tsuku's or the shell's own wording.
- [ ] With a stub `tsuku` first on PATH that always exits 1, the run exits non-zero and its output contains `.tsuku-recipes/koto.toml`.
- [ ] With a stub `tsuku` first on PATH that always exits 0, the run exits non-zero and its output contains `validator accepted a non-recipe`; the real recipe is never reported as checked.
- [ ] The non-TOML self-check file lives outside the work tree and is gone after every exit: success, a rejected recipe, a validator that accepts junk, and a missing recipe. The recipe file's content is byte-identical before and after each run.
- [ ] Nothing on the pull-request path turns a failure into success: no `||` fallback, no `set +e`, and no `continue-on-error` on the static-checks step that runs it.
- [ ] With `SUITE_EVENT=push` the script still runs `tsuku install tsukumogami/koto -y` and then `koto version` (checked with stubs that record their calls, in that order), and any other `SUITE_EVENT` value is still refused with exit 2.
- [ ] With `SUITE_EVENT` unset, the script behaves as the pull-request path does.

**Check**: From the repository root with tsuku 0.15.2 or later, run `SUITE_EVENT=pr bash scripts/ci/tsuku-distributed-install.sh` and see exit 0 with `git status --porcelain` empty. Then, restoring the recipe after each case, replace `.tsuku-recipes/koto.toml` with the line `this is not a recipe`, and separately delete it. In each case see a non-zero exit and `.tsuku-recipes/koto.toml` in the output. Put a stub `tsuku` that always exits 1 first on PATH and see a non-zero exit with `.tsuku-recipes/koto.toml` printed. Put a stub that always exits 0 first on PATH and see a non-zero exit printing `validator accepted a non-recipe`. After the stub runs, confirm no leftover self-check file remains in the temp directory and `git status --porcelain` is empty.

**Dependencies**: None

**Files**: `scripts/ci/tsuku-distributed-install.sh`

### Step 2: validate passes only on success, naming a draft's cloud exemption

**Goal**: The `validate` job passes only when all six needed jobs are `success`, with one exception: `cloud-integration` may be `skipped` on a draft pull request, and the log and step summary then say Cloud Integration Tests is exempt. Any other result fails the job and names each rejected job and its result. The rule runs outside GitHub Actions through `scripts/ci/check-needs.sh`, and its test runs in static-checks on every pull request.

**Acceptance Criteria**:

- [ ] `bash scripts/ci/check-needs.sh --draft false` with all six jobs (`tests`, `static-checks`, `debug-suites`, `msrv`, `release-suites`, `cloud-integration`) at `success` exits 0 and prints no `::notice::` line; the same with `--draft true` also exits 0 with no notice.
- [ ] With `--draft true` and `cloud-integration=skipped`, the other five at `success`, it exits 0, prints a `::notice::` line, and appends a line to the file named by `GITHUB_STEP_SUMMARY`; both lines contain `Cloud Integration Tests`, `exempt` and `draft`. With `GITHUB_STEP_SUMMARY` unset it still exits 0 and writes no summary file.
- [ ] `cloud-integration=skipped` with `--draft false` (or an empty draft value) exits 1 with an `::error::` line naming `cloud-integration` and `skipped`; `cloud-integration=cancelled` exits 1 naming `cloud-integration` and `cancelled`, with `--draft true` and with `--draft false`.
- [ ] Each of `tests`, `static-checks`, `debug-suites`, `msrv` and `release-suites` at `failure`, `cancelled` or `skipped` exits 1 and names that job and result, draft or not; `tests=failure` with `msrv=cancelled` exits 1 and prints an error line for both.
- [ ] A run that omits one of the six jobs, repeats one, names an unknown job, passes an argument without `=`, or leaves out `--draft` exits 2 and prints a usage message.
- [ ] `scripts/ci/run-suites_test.sh` passes with `check-needs-test` listed in `static-checks.list` after `release-required-checks` and before the pull-request-only `ci-downloads` entry, with `tsuku-distributed-install` still last; the push pin reads `... release-required-checks check-needs-test tsuku-distributed-install` and the pull-request pin `... release-required-checks check-needs-test ci-downloads tsuku-distributed-install`. The entry runs `bash scripts/ci/check-needs_test.sh` on `pr,push`.
- [ ] `scripts/check-workflow-reservations.sh` reports no dropped or unchecked needed job, since all six `needs.<job>.result` expressions appear literally in the `validate` job's `run:` text.
- [ ] On the implementation's draft pull request, the `validate` log shows the Cloud Integration Tests exemption notice and the job passes; on a ready pull request or a push, a skipped `cloud-integration` makes `validate` fail.
- [ ] The diff leaves the `cloud-integration` job byte-for-byte unchanged, leaves every retried install step that uses `./.github/actions/ci-download` (and the action itself) unchanged, the check names `validate` and `Cloud Integration Tests` unchanged, and touches only files under `.github/workflows/`, `scripts/ci/` and `docs/`, with nothing under `wip/`.
- [ ] The `validate` job runs with `permissions: contents: read` and a checkout that persists no credentials and fetches only `scripts/ci`, so the script is on disk when the Check results step runs.

**Check**: Run `bash scripts/ci/check-needs_test.sh` and see every case in the matrix pass (exit 0), then `bash scripts/ci/run-suites_test.sh` (exit 0), then `bash scripts/check-workflow-reservations.sh` against the base and see no dropped or unchecked needed job. Run `git diff origin/main -- .github/workflows/validate.yml` and confirm the `cloud-integration` job is untouched, and `git diff --name-only origin/main` shows only `.github/workflows/`, `scripts/ci/` and `docs/` paths. Open the pull request as a draft and read the `validate` log for the Cloud Integration Tests exemption notice.

**Dependencies**: Step 1

**Files**: `scripts/ci/check-needs.sh`, `scripts/ci/check-needs_test.sh`, `scripts/ci/static-checks.list`, `scripts/ci/run-suites_test.sh`, `.github/workflows/validate.yml`

## Implementation Sequence

The steps run in order in one pull request. Step 2 touches different files from step 1, but it follows the skeleton so its static-checks entry lands beside a recipe entry that already fails closed.
