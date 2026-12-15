---
schema: prd/v1
status: Draft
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
upstream: docs/briefs/BRIEF-koto-recipe-required-check.md
source_issue: 242
---

# PRD: CI checks that can't pass without running

## Status

Draft

## Problem Statement

koto's pull requests merge on one required check, `validate`, the last job
in `.github/workflows/validate.yml`. It stands for six jobs: the test
suite, the static checks, the debug and release suites, the MSRV build and
the cloud integration tests. Contributors and maintainers read a green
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

### Functional

- **R1.** On a pull request, the recipe entry validates
  `.tsuku-recipes/koto.toml` with `tsuku validate --strict`, and the
  entry fails when that command exits non-zero, whatever the cause: an
  invalid recipe, a missing file, or a tsuku without the command.
- **R2.** No fallback in the recipe entry's pull-request path turns a
  non-zero exit into success.
- **R3.** When the recipe fails validation, the entry's output names the
  recipe by its repository path, `.tsuku-recipes/koto.toml`, in addition
  to whatever tsuku prints.
- **R4.** Before it reports a pass, the pull-request path confirms that
  the same validation command rejects a file that isn't a recipe. If the
  command accepts it, the entry fails and says the validator can't be
  trusted.
- **R5.** The `validate` job fails unless each job in its `needs` has
  result `success`, with one exception: the cloud integration job may be
  `skipped` when the run is for a draft pull request.
- **R6.** When `validate` passes under the exception in R5, its own log
  carries a notice and its step summary a line, each naming the cloud
  integration job and saying it was exempt because the pull request is a
  draft.
- **R7.** When `validate` fails, its output names each job whose result
  was not accepted, with that result.
- **R8.** On a push to main, the recipe entry keeps installing koto
  through the distributed recipe and running the installed binary, as
  today.

### Non-functional

- **R9.** The change touches only CI workflow files and CI helper scripts
  (plus this PRD and its downstream scoping documents). No product code
  changes.
- **R10.** The names `validate` and `Cloud Integration Tests` stay as
  they are, since the release gate keys on them, and the cloud
  integration job's definition is left unchanged.
- **R11.** The `validate` job's result check keeps each
  `needs.<job>.result` expression literal in its `run:` text, where
  koto's workflow-reservation check looks for it.

## Acceptance Criteria

- [ ] On a branch whose `.tsuku-recipes/koto.toml` holds text that is not
      a recipe, running `SUITE_EVENT=pr bash scripts/ci/tsuku-distributed-install.sh`
      with tsuku 0.15.2 or later on PATH exits non-zero, and its output
      contains `.tsuku-recipes/koto.toml`.
- [ ] On a branch with the recipe unchanged, the same command exits 0.
- [ ] With a stub `tsuku` on PATH that exits 0 for every argument, the
      same command exits non-zero and says the validator accepted a
      non-recipe.
- [ ] With a stub `tsuku` on PATH that exits 1 for every argument (as a
      tsuku without the command would), the same command exits non-zero.
- [ ] `scripts/ci/tsuku-distributed-install.sh` contains no `||` fallback
      on its validation command.
- [ ] On a draft koto pull request with a trivial change, `validate`
      passes with the cloud integration job skipped, and its log and step
      summary both name `Cloud Integration Tests` (or `cloud-integration`)
      as exempt because the pull request is a draft.
- [ ] On a ready pull request or a push to main, a cloud integration
      result of `skipped` or `cancelled` makes `validate` fail, naming the
      job and the result. This can be shown by running the result check's
      logic with those values substituted.
- [ ] A result of `cancelled` or `skipped` for any of the other five
      needed jobs makes `validate` fail, naming the job.
- [ ] `scripts/check-workflow-reservations.sh` reports no needed job
      whose result `validate` doesn't check, and no job dropped from
      `validate`'s `needs`.
- [ ] `bash scripts/ci/run-suites_test.sh` passes.
- [ ] `git diff --name-only origin/main...HEAD` lists only files under
      `.github/workflows/`, `scripts/ci/` and `docs/`.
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
Keeping the cloud job's definition unchanged (R10) avoids the secrets
reservation and keeps the release gate's check names stable.
