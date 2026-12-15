---
schema: brief/v1
status: Accepted
problem: |
  Two parts of koto's pull-request CI report green without having tested
  anything: the recipe step calls a tsuku command that doesn't exist and
  turns the error into success, and the `validate` check counts a skipped
  or cancelled cloud integration job as a pass.
outcome: |
  A green `validate` on a koto pull request means every job it stands for
  ran and passed, or its own output names the one job that was exempt and
  why. A pull request that breaks the recipe goes red, naming the recipe.
motivating_context: |
  tsukumogami/koto#242 measured that the recipe step has never validated
  anything. The same audit found the aggregate check's leniency toward
  the cloud integration job, which hides the same kind of gap.
---

# BRIEF: CI checks that can't pass without running

## Status

Accepted

## Problem Statement

koto's pull requests merge on one required check, `validate`, the last job
in `.github/workflows/validate.yml`. It stands for six jobs: the test suite,
the static checks, the debug and release suites, the MSRV build and the
cloud integration tests. A reviewer reads a green `validate` as "all of
that ran and passed". Two gaps make that reading wrong.

The first is the recipe check. On a pull request, the
`tsuku-distributed-install` entry of the static checks runs
`scripts/ci/tsuku-distributed-install.sh`, which calls
`tsuku recipe validate .tsuku-recipes/koto.toml`. tsuku has no `recipe`
command, so the call always fails, and the script's `|| echo` fallback
turns that failure into a passing step. The issue measured it against the
tsuku release CI installs: the step has never validated koto's recipe. A
pull request that replaces the recipe with text that isn't a recipe passes
it today, and the break shows up only after merge, when the push to main
tries to install koto through that recipe.

The second is the aggregate itself. Five of the six jobs must be exactly
`success`, but the cloud integration job fails the check only on
`failure`. That rule exists because the job is skipped on draft pull
requests, but it also lets `cancelled` and any other skip through, and when
the draft skip does happen, nothing in the check's output says the job
didn't run. A green check can therefore stand for a job that never started,
and a reader can't tell.

## User Outcome

A contributor whose pull request breaks the recipe sees the static checks,
and so `validate`, go red, with output that names `.tsuku-recipes/koto.toml`
as the file that failed. One whose pull request leaves the recipe alone
sees the same green as today.

A reviewer looking at a green `validate` can trust that each job behind it
ran and succeeded. On a draft pull request, where the cloud job doesn't
run, the check either waits for that job or says in its own output that
the job was exempt and that this was a draft, so the gap is visible instead
of silent. Either behavior meets this outcome. Any other skipped or
cancelled job turns the check red.

## User Journeys

A contributor edits the recipe, makes a mistake that leaves it unparseable,
and opens a pull request. The static checks fail on the recipe entry, the
log names the recipe, and `validate` is red until they fix it.

A contributor opens a draft pull request with a small change. `validate`
finishes, and its log and step summary say the cloud integration job was
exempt because the pull request is a draft (or the job ran and the check
waited for it). Marking the pull request ready runs the cloud job, and
`validate` then requires it to succeed.

A maintainer reviewing a pull request sees `validate` green and merges it
without opening each job, because no job behind that green can have been
skipped or cancelled unless the check said so.

## Scope Boundary

In scope:

- The pull-request form of the recipe step: the command it runs, and that a
  failed validation fails the step and names the recipe.
- The `validate` job's result check: which job results count as passing,
  and what it prints when it lets a job through as exempt.
- How a draft pull request's cloud integration job is treated, which the
  requirements settle.

Out of scope:

- Branch protection and required-check settings on the repository.
- The push-to-main form of the recipe step, which installs koto through
  the recipe and already fails when the install fails.
- What the cloud integration job does when its storage secrets are absent,
  as on a fork; that is the job's own behavior, not the aggregate's.
- Test time bounds, session-environment leaks in tests, and retries for
  tool downloads in the setup and install steps, which other work owns.
- Any change to koto's product code.

## References

- tsukumogami/koto#242, which measured the recipe step's behavior.
- `.github/workflows/validate.yml` and
  `scripts/ci/tsuku-distributed-install.sh`, the files the gaps live in.
