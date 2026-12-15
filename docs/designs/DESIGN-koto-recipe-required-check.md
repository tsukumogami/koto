---
schema: design/v1
status: Draft
problem: |
  Two shell fragments in koto's CI turn a missing check into a pass. The
  pull-request branch of scripts/ci/tsuku-distributed-install.sh calls
  `tsuku recipe validate`, a command no tsuku has, and swallows the error
  with `|| echo`. The `validate` job's Check results step accepts any
  cloud-integration result except `failure`, so a skipped or cancelled run
  goes through without a word.
upstream: docs/prds/PRD-koto-recipe-required-check.md
---

# DESIGN: CI checks that can't pass without running

## Status

Draft

## Context and Problem Statement

koto's branch protection requires one check, `validate`, the aggregate job at
the end of `.github/workflows/validate.yml`. It `needs` six jobs (tests,
static-checks, debug-suites, msrv, release-suites, cloud-integration), runs
with `if: always()`, and decides in one inline `run:` block. Five jobs must be
`success`; cloud-integration fails the check only when its result is
`failure`. That rule exists because cloud-integration carries
`if: ${{ github.event.pull_request.draft != true }}` and uses R2 secrets, so a
draft pull request skips it. But the same rule also accepts `cancelled`, and
accepts `skipped` on a ready pull request or a push, and nothing in the job's
output says that a job was let through.

The recipe check sits inside the static-checks job. `scripts/ci/static-checks.list`
ends with the entry `tsuku-distributed-install | pr,push | * | - | bash
scripts/ci/tsuku-distributed-install.sh`. On a pull request (`SUITE_EVENT=pr`,
or unset for a local run) the script runs `tsuku recipe validate
.tsuku-recipes/koto.toml || echo "Recipe validation not available, skipping"`.
No tsuku release has a `recipe validate` subcommand, so the step has always
printed the skip line and exited 0. The command that does exist is
`tsuku validate <file>`. It is present unchanged in the tsuku version CI pins
(0.15.2, installed by the pinned setup-tsuku action) and in 0.16.0, runs
offline, prints `Valid recipe: koto` with exit 0 for the real recipe (with and
without `--strict`), and exits 1 with a TOML parse error for a file that isn't
a recipe. On failure it names the recipe (`koto.toml`) but not the repository
path.

The PRD this design answers asks for these behaviors, restated here so the
design stands on its own:

- The pull-request path of the recipe step runs `tsuku validate --strict
  .tsuku-recipes/koto.toml` and exits non-zero on any failure, including a
  missing recipe file or a missing `tsuku` (R1). No `||` fallback, `set +e`
  or `continue-on-error` may hide that (R2), and any failure prints the path
  `.tsuku-recipes/koto.toml` (R3).
- Before it trusts the validator, the step feeds it a temporary file that
  isn't TOML, outside the work tree. If the validator accepts it, the step
  fails with the line `validator accepted a non-recipe`. The temp file is
  removed on every exit and the real recipe is never modified (R4).
- `validate` passes only when all six needed jobs are `success`, with one
  exception: cloud-integration may be `skipped` on a draft pull request (event
  `pull_request` and `github.event.pull_request.draft` true). `cancelled` and
  `failure` are never accepted, and `skipped` isn't accepted outside a draft
  (R5).
- When the exception is used, the job emits a `::notice::` annotation and a
  step-summary line, each naming `Cloud Integration Tests`, the word `exempt`
  and the word `draft`. Neither appears otherwise (R6). On failure, the job
  names every job whose result it didn't accept, with that result (R7).
- The push path of the recipe step (install through the distributed recipe,
  then `koto version`) is unchanged (R8).
- The aggregate rule can run outside Actions, given six results and a draft
  flag, and a test of it runs in CI on pull requests (R9).
- Changes stay in `.github/workflows/`, `scripts/ci/` and `docs/`, with
  nothing under `wip/` (R10). The check names `validate` and
  `Cloud Integration Tests` don't change, and the cloud-integration job is
  byte-for-byte unchanged (R11). Every `needs.<job>.result` expression stays
  literal in the `validate` job's `run:` text (R12).

Three existing guards shape where code can go. `scripts/check-workflow-reservations.sh`
flags any change to a job that uses secrets (cloud-integration), any added or
removed line under `scripts/ci` matching a weakening pattern (`|| echo`,
`true`, `:`, `exit`, `{`), and any needed job whose `needs.<job>.result` isn't
literal in the `validate` job's run text; a flag is not a block, it routes the
change to a person. `scripts/ci/run-suites_test.sh` pins every static-checks
list entry name per event and expects `tsuku-distributed-install` to stay
last. `prepare-release.yml` keys the release gate on the check names
`validate` and `Cloud Integration Tests`.

## Decision Drivers

- A green `validate` has to mean each job ran and passed, or the output names
  the one job it let through and why (PRD R5 to R7).
- The recipe step must fail closed: a missing tool, missing file or a
  validator that accepts anything must turn red, not skip (R1 to R4).
- No change to the cloud-integration job, the check names, or branch
  protection: they feed the reservation guard, the release gate and the
  required-check settings (R11).
- The aggregate rule must be testable on a laptop with no GitHub context, and
  that test must run in CI (R9), so the rule can't live only as inline YAML.
- Keep `needs.<job>.result` literal in the run text so the reservation guard
  keeps seeing every needed job (R12).
- Stay inside the static-checks runner's conventions: list entries are pinned
  in `run-suites_test.sh`, and `tsuku-distributed-install` stays last.
- Small, plain bash with `set -euo pipefail`, matching the other scripts
  under `scripts/ci/`; no new tool the runner image doesn't already have.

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
