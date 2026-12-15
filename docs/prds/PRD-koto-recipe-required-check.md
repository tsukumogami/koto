---
schema: prd/v1
status: In Progress
problem: |
  koto pull requests merge on one aggregate check, `validate`, that
  reviewers read as "every job behind it ran and passed". The recipe entry
  of the static checks calls a tsuku command that doesn't exist and turns
  the error into a pass, so koto's recipe has never been validated. The
  aggregate also lets a skipped or cancelled cloud integration job through
  and says nothing when it does.
goals: |
  A green `validate` means each job it stands for ran and succeeded, or its
  own output names the job it let through as exempt and why. A pull request
  that breaks the recipe turns red, and the failure names the recipe file.
source_issue: 242
absorbed: docs/briefs/BRIEF-koto-recipe-required-check.md
---

# PRD: CI checks that can't pass without running

## Status

In Progress

Absorbed [BRIEF](docs/briefs/BRIEF-koto-recipe-required-check.md); carried in Absorbed Brief.

## Absorbed Brief

**Why this exists.** koto's pull requests merge on one check, `validate`,
that people read as "every job behind it ran and passed". Two parts of
that check pass without having tested anything: the recipe entry calls a
tsuku command that doesn't exist and turns the error into success, and the
aggregate lets the cloud integration job through when it was skipped or
cancelled, without saying so.

**The outcome.** A contributor who breaks the recipe sees `validate` go
red with the recipe named; one who leaves it alone sees the same green as
today. A maintainer can trust a green `validate`: every job behind it ran
and succeeded, or the check's own output names the one job it let through
as exempt, the cloud job on a draft pull request, and says why.

**Who it serves.** A contributor editing the recipe; a contributor opening
a draft pull request; a maintainer merging on the one required check.

**The boundary.** In: the pull-request form of the recipe entry and the
`validate` job's result check, including how a draft's skipped cloud job
is reported. Out: branch protection settings, the push-to-main install,
the cloud job's own behavior without secrets, test time bounds,
session-environment leaks, tool download retries, and product code.

## Problem Statement

koto's pull requests merge on one required check, `validate`, the last job
in `.github/workflows/validate.yml`. It stands for six jobs: `tests`,
`static-checks`, `debug-suites`, `msrv`, `release-suites` and
`cloud-integration` (display name `Cloud Integration Tests`). Contributors and maintainers read a green
`validate` as "all of that ran and passed". Two gaps make that wrong.

On a pull request, the `tsuku-distributed-install` entry of the static
checks runs `scripts/ci/tsuku-distributed-install.sh`, which calls
`tsuku recipe validate .tsuku-recipes/koto.toml || echo "...skipping"`.
tsuku has no `recipe` command, so the call always fails and the fallback
turns the failure into a pass. Issue #242 measured it: CI has never
validated koto's recipe. A pull request that breaks the recipe merges
green, and the break surfaces only after merge, when the push to main
installs koto through it.

The aggregate requires five of its six jobs to be exactly `success`, but
fails on the cloud integration job only when that job's result is
`failure`. The leniency exists because the job is skipped on draft pull
requests. It also lets `cancelled` through, and when the draft skip
happens, nothing in the check's output says the job didn't run.

## Goals

A contributor whose pull request breaks the recipe sees `validate` go red,
with a failure that names `.tsuku-recipes/koto.toml`. One who leaves the
recipe alone sees the same green as today.

A maintainer can trust a green `validate`: each job behind it ran and
succeeded, unless the check's own output names a job as exempt and says
why. On a draft pull request the cloud integration job is that one named
exemption. No other skip or cancellation passes.

## User Stories

As a contributor editing the recipe, I want a pull request that leaves the
recipe unparseable to fail CI with the recipe named, so that I fix it
before merge instead of breaking installs after it.

As a contributor opening a draft pull request with a small change, I want
`validate` to finish and tell me the cloud integration job was exempt
because the pull request is a draft, so that I know what still has to run
when I mark it ready.

As a maintainer reviewing a ready pull request, I want a green `validate`
to mean that no job behind it was skipped or cancelled, so that I can merge
on that one check without opening each job.

## Requirements

The recipe entry's pull-request path is the script run with
`SUITE_EVENT=pr`, or with `SUITE_EVENT` unset (a local run); `push` is the
push-to-main path, and any other value is refused as today. A draft pull
request is a run whose event is `pull_request` and whose
`github.event.pull_request.draft` is `true`; every other run (a ready pull
request, a push to main) is not a draft.

### Functional

- **R1.** On the pull-request path, the recipe entry validates
  `.tsuku-recipes/koto.toml` with `tsuku validate --strict`, and the
  entry exits non-zero when that command exits non-zero, whatever the
  cause: an invalid recipe, a missing recipe file, or a tsuku without the
  command.
- **R2.** No construct on the pull-request path turns the validation
  command's non-zero exit into success: no `||` fallback, no `set +e`
  around it, no `continue-on-error` on the step that runs it.
- **R3.** Whenever the pull-request path fails, its output contains the
  recipe's repository path, `.tsuku-recipes/koto.toml`, in addition to
  whatever tsuku prints.
- **R4.** Before it validates the real recipe, the pull-request path
  writes a file that is not valid TOML to a temporary directory outside
  the work tree and runs the same validation command on it. If the
  command exits 0 there, the entry exits non-zero and prints a line
  containing `validator accepted a non-recipe`. The temporary file is
  removed on every exit, and the real recipe is never modified.
- **R5.** The `validate` job fails unless each of its six needed jobs has
  result `success`, with one exception: `cloud-integration` may have
  result `skipped` when the run is a draft pull request. `cancelled`,
  `failure` and, outside a draft, `skipped` are never accepted for any
  job.
- **R6.** When `validate` passes under the exception in R5, it prints a
  GitHub `::notice::` annotation and appends a line to the step summary,
  each containing `Cloud Integration Tests`, the word `exempt` and the
  word `draft`. When no exception applied, it prints neither.
- **R7.** When `validate` fails, its output names every job whose result
  was not accepted, each with its result.
- **R8.** On the push-to-main path, the recipe entry still installs koto
  through the distributed recipe and runs the installed `koto version`,
  unchanged.
- **R9.** The rule in R5 to R7 can be run outside GitHub Actions, given
  the six results and the draft flag as inputs, and a test that exercises
  it runs in CI on every pull request.

### Non-functional

- **R10.** The change touches only files under `.github/workflows/` and
  `scripts/ci/`, plus this PRD and its downstream scoping documents
  under `docs/`. No product code changes, and no file under `wip/` is
  left on the branch.
- **R11.** The job names `validate` and `Cloud Integration Tests` stay
  as they are, since the release gate keys on them, and the
  `cloud-integration` job's definition is left byte-for-byte unchanged.
- **R12.** The `validate` job's `run:` text keeps each
  `needs.<job>.result` expression for its six needed jobs literal, where
  koto's workflow-reservation check looks for it.

## Acceptance Criteria

Recipe entry, run from the repository root as
`SUITE_EVENT=pr bash scripts/ci/tsuku-distributed-install.sh` with tsuku
0.15.2 or later on PATH unless a stub is named:

- [ ] With `.tsuku-recipes/koto.toml` replaced by the single line
      `this is not a recipe`, the command exits non-zero and its output
      contains `.tsuku-recipes/koto.toml`. (R1, R3)
- [ ] With `.tsuku-recipes/koto.toml` deleted, the command exits non-zero
      and its output contains `.tsuku-recipes/koto.toml`. (R1, R3)
- [ ] With the recipe unchanged, the command exits 0, and
      `git status --porcelain` is empty afterwards. (R1, R4)
- [ ] With a stub `tsuku` first on PATH that exits 0 for every argument,
      the command exits non-zero and its output contains
      `validator accepted a non-recipe`. (R4)
- [ ] With a stub `tsuku` first on PATH that exits 1 for every argument,
      the command exits non-zero and its output contains
      `.tsuku-recipes/koto.toml`. (R1, R2, R3)
- [ ] `scripts/ci/tsuku-distributed-install.sh` contains no `||`,
      `set +e` or `continue-on-error` on its pull-request path, and the
      `static-checks` job adds no `continue-on-error`. (R2)
- [ ] The `push)` branch of the script still runs
      `tsuku install tsukumogami/koto -y` followed by `koto version`. (R8)

Aggregate rule, run outside Actions with the six results and the draft
flag as inputs (R9):

- [ ] All six `success`, not a draft: passes, prints no exemption
      notice. (R5, R6)
- [ ] All six `success`, draft: passes, prints no exemption notice. (R6)
- [ ] Five `success` and `cloud-integration` `skipped`, draft: passes,
      prints a `::notice::` line and a step-summary line, each containing
      `Cloud Integration Tests`, `exempt` and `draft`. (R5, R6)
- [ ] Five `success` and `cloud-integration` `skipped`, not a draft:
      fails, naming `cloud-integration` and `skipped`. (R5, R7)
- [ ] Five `success` and `cloud-integration` `cancelled`, draft and not a
      draft: both fail, naming `cloud-integration` and `cancelled`. (R5,
      R7)
- [ ] For each of the other five jobs, a result of `skipped`, `cancelled`
      or `failure` with the rest `success` fails, naming that job and its
      result, draft or not. (R5, R7)
- [ ] `tests` `failure` and `msrv` `cancelled` together: fails, naming
      both with their results. (R7)
- [ ] The test that covers the cases above is an entry of a list
      `validate.yml` runs on pull requests, and
      `bash scripts/ci/run-suites_test.sh` passes. (R9)

Workflow file and diff:

- [ ] Each of `needs.tests.result`, `needs.static-checks.result`,
      `needs.debug-suites.result`, `needs.msrv.result`,
      `needs.release-suites.result` and `needs.cloud-integration.result`
      appears literally in the `validate` job's `run:` text, and
      `scripts/check-workflow-reservations.sh` prints no line about a
      dropped or unchecked needed job. (R12)
- [ ] `git diff origin/main...HEAD -- .github/workflows/validate.yml`
      shows no change inside the `cloud-integration` job, and the names
      `validate` and `Cloud Integration Tests` are unchanged. (R11)
- [ ] `git diff --name-only origin/main...HEAD` lists only files under
      `.github/workflows/`, `scripts/ci/` and `docs/`, none under `wip/`.
      (R10)
- [ ] On the implementation's draft pull request, the `validate` job's
      log shows the exemption notice for `Cloud Integration Tests`; this
      confirms the local criteria above against a live run. (R6)
- [ ] The pull request references koto#242 and closes it.

## Out of Scope

- Branch protection and required-check settings on the repository.
- The push-to-main form of the recipe entry, which already fails when the
  install fails.
- The cloud integration job's early exit with success when its storage
  secrets are absent, as on a fork. The job reports `success` there, so the
  aggregate can't see it; changing it means editing a job that uses
  secrets, which is a separate decision.
- Test time bounds, session-environment leaks in tests, and retries for
  tool downloads in the setup and install steps, which other work owns.
- Running the cloud integration job on draft pull requests.
- Product code.

## Known Limitations

- `--strict` makes any future tsuku warning about the recipe a failure.
  CI pins tsuku, so that can happen only when the recipe changes or the
  pin moves, which are the moments a reviewer should see it.
- The aggregate trusts the cloud integration job's own `success`. A fork's
  run, which has no storage secrets, reports success without testing
  cloud storage.
- `tsuku validate` checks structure, not downloads: a wrong URL or
  checksum source still passes it. The push-to-main install catches those.
- Removing the `|| echo` line is itself a change koto's
  workflow-reservation check prints for a person to approve, since it
  flags any added or removed fallback line under `scripts/ci/`. That is
  expected: the reviewer confirms the line went away rather than came in.

## Decisions and Trade-offs

**Draft pull requests keep skipping the cloud job, and `validate` names
the exemption.** The alternative was to run the cloud job on drafts too.
That means editing a job that uses storage secrets, which koto's
workflow-reservation check holds for a person's approval, and it adds
runner time and storage use on every draft push for no coverage gain:
marking a pull request ready reruns the workflow, cloud job included, and
a draft can't merge. Naming the exemption in the aggregate's output closes
the silent part of the gap at no cost. This settles the brief's first open
question.

**The recipe entry uses `tsuku validate --strict`.** The issue measured
`tsuku validate` discriminating on broken recipes; it exists unchanged
from tsuku 0.15.2, the version CI pins, through 0.16.0, makes no network
calls, and exits 0 or 1. The real recipe passes with and without
`--strict`. Strict mode also fails on warnings, such as a missing version
source, which matter for a recipe users install from. Plain
`tsuku validate` was the alternative; it lets those warnings through. This
settles the brief's second open question.

**The entry checks its own validator.** The original defect was a check
that passed while testing nothing. Requiring the validator to reject a
non-recipe before trusting its pass (R4) catches the next version of it, a
validator that accepts everything, which removing the fallback alone
wouldn't.

**Only the aggregate changes for the draft case, not the cloud job.**
Keeping the cloud job's definition unchanged (R11) avoids the secrets
reservation and keeps the release gate's check names stable.

**The aggregate rule is testable outside Actions.** A result check that
only runs inside a live workflow can be verified only by pushing branches
with jobs forced into each state, which nobody does, so its edge cases go
unchecked. Requiring the rule to run on plain inputs, with a test in CI
(R9), lets every combination in the acceptance criteria be checked on
each pull request.
