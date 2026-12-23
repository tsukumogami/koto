---
schema: design/v1
status: Current
problem: |
  Two shell fragments in koto's CI turn a missing check into a pass. The
  pull-request branch of scripts/ci/tsuku-distributed-install.sh calls
  `tsuku recipe validate`, a command no tsuku has, and swallows the error
  with `|| echo`. The `validate` job's Check results step accepts any
  cloud-integration result except `failure`, so a skipped or cancelled run
  goes through without a word.
decision: |
  The recipe step checks that tsuku and the recipe are present, proves the
  validator rejects a file that isn't TOML, then runs `tsuku validate
  --strict .tsuku-recipes/koto.toml` with no fallback, naming the recipe
  path on every failure. The aggregate rule moves into
  scripts/ci/check-needs.sh, which knows the six needed jobs, accepts only
  `success` except a cloud-integration skip on a draft pull request, and
  reports that exemption as a notice and a step-summary line. A new
  static-checks entry runs its test on every pull request.
rationale: |
  A script is the only form of the rule that can be tested outside Actions,
  and passing literal `needs.<job>.result` arguments keeps the reservation
  check working unchanged. Keeping the draft skip and naming it avoids
  touching the secrets-using cloud job, the check names and branch
  protection. The validator self-check is what stops the recipe step from
  silently passing again if tsuku's command ever changes.
decision_provenance: inline-resolved
absorbed:
  - docs/briefs/BRIEF-koto-recipe-required-check.md
  - docs/prds/PRD-koto-recipe-required-check.md
---

# DESIGN: CI checks that can't pass without running

## Status

Current

Absorbed [BRIEF-koto-recipe-required-check](docs/briefs/BRIEF-koto-recipe-required-check.md); carried in Absorbed Brief.

Absorbed [PRD-koto-recipe-required-check](docs/prds/PRD-koto-recipe-required-check.md); carried in Absorbed PRD.

## Absorbed Brief

**Why this exists.** koto's pull requests merge on one check, `validate`,
that people read as "every job behind it ran and passed". Two parts of that
check pass without having tested anything: the recipe entry calls a tsuku
command that doesn't exist and turns the error into success, and the
aggregate lets the cloud integration job through when it was skipped or
cancelled, without saying so.

**The outcome.** A contributor who breaks the recipe sees `validate` go red
with the recipe named; one who leaves it alone sees the same green as today.
A maintainer can trust a green `validate`: every job behind it ran and
succeeded, or the check's own output names the one job it let through as
exempt, the cloud job on a draft pull request, and says why.

**Who it serves.** A contributor editing the recipe; a contributor opening a
draft pull request, who should learn what still has to run when it's marked
ready; a maintainer merging on the one required check without opening each
job.

**The boundary.** In: the pull-request form of the recipe entry and the
`validate` job's result check, including how a draft's skipped cloud job is
reported. Out: branch protection and required-check settings, the
push-to-main install, the cloud job's own early success without storage
secrets (as on a fork), running the cloud job on drafts, test time bounds,
session-environment leaks, tool download retries, and product code.

## Absorbed PRD

**Terms.** The recipe entry's pull-request path is
`scripts/ci/tsuku-distributed-install.sh` run with `SUITE_EVENT=pr` or with
`SUITE_EVENT` unset (a local run); `push` is the push-to-main path; any other
value is refused as today. A draft pull request is a run whose event is
`pull_request` and whose `github.event.pull_request.draft` is `true`; a ready
pull request and a push to main are not drafts.

**Requirements.**

- **R1.** The pull-request path validates `.tsuku-recipes/koto.toml` with
  `tsuku validate --strict` and exits non-zero whenever that fails, whatever
  the cause: an invalid recipe, a missing recipe file, or a tsuku without
  the command.
- **R2.** Nothing on that path turns the failure into success: no `||`
  fallback, no `set +e` around it, no `continue-on-error` on its step.
- **R3.** Every failure of the pull-request path prints the repository path
  `.tsuku-recipes/koto.toml`, besides whatever tsuku prints.
- **R4.** Before validating the real recipe, the path runs the same command
  on a file that isn't TOML, in a temporary directory outside the work tree.
  If that exits 0, the entry fails with a line containing `validator
  accepted a non-recipe`. The temporary file is removed on every exit and
  the real recipe is never modified.
- **R5.** `validate` fails unless all six needed jobs are `success`, except
  that `cloud-integration` may be `skipped` on a draft pull request.
  `cancelled`, `failure`, and `skipped` outside a draft are never accepted.
- **R6.** When `validate` passes under that exception, it prints a
  `::notice::` annotation and appends a step-summary line, each containing
  `Cloud Integration Tests`, `exempt` and `draft`; otherwise it prints
  neither.
- **R7.** When `validate` fails, it names every job whose result it didn't
  accept, with that result.
- **R8.** The push-to-main path still installs koto through the distributed
  recipe and runs the installed `koto version`, unchanged.
- **R9.** The rule in R5 to R7 runs outside GitHub Actions given six results
  and a draft flag, and a test of it runs in CI on every pull request.
- **R10.** Changes stay under `.github/workflows/`, `scripts/ci/` and
  `docs/`; no product code, and nothing left under `wip/`.
- **R11.** The names `validate` and `Cloud Integration Tests` stay, since
  the release gate keys on them, and the `cloud-integration` job is
  byte-for-byte unchanged.
- **R12.** Each `needs.<job>.result` for the six needed jobs stays literal
  in the `validate` job's `run:` text, where the workflow-reservation check
  looks for it.

**Acceptance criteria.** For the recipe entry, run from the repository root
as `SUITE_EVENT=pr bash scripts/ci/tsuku-distributed-install.sh` with tsuku
0.15.2 or later unless a stub is named:

- [ ] The recipe replaced by the line `this is not a recipe`, or deleted:
      exits non-zero, output contains `.tsuku-recipes/koto.toml`. (R1, R3)
- [ ] The recipe unchanged: exits 0, and `git status --porcelain` is empty
      afterwards. (R1, R4)
- [ ] A stub `tsuku` that always exits 0: exits non-zero with `validator
      accepted a non-recipe`. A stub that always exits 1: exits non-zero
      with `.tsuku-recipes/koto.toml`. (R1 to R4)
- [ ] No `||`, `set +e` or `continue-on-error` on the pull-request path or
      the static-checks job; the `push)` branch still runs `tsuku install
      tsukumogami/koto -y` then `koto version`. (R2, R8)

For the aggregate rule, run outside Actions (R9):

- [ ] All six `success`, draft or not: passes with no exemption notice.
      (R5, R6)
- [ ] Cloud `skipped` on a draft: passes with the notice and summary line.
      Cloud `skipped` not on a draft, or `cancelled` either way: fails,
      naming `cloud-integration` and its result. (R5 to R7)
- [ ] Any other job at `skipped`, `cancelled` or `failure`: fails, naming
      it and its result, draft or not; `tests` `failure` with `msrv`
      `cancelled` names both. (R5, R7)
- [ ] The test is an entry of a list `validate.yml` runs on pull requests,
      and `bash scripts/ci/run-suites_test.sh` passes. (R9)

For the workflow and diff:

- [ ] All six `needs.<job>.result` appear literally in the `validate` run
      text, and `scripts/check-workflow-reservations.sh` reports no dropped
      or unchecked needed job. (R12)
- [ ] The diff leaves the `cloud-integration` job and both check names
      unchanged (R11), and touches only `.github/workflows/`, `scripts/ci/`
      and `docs/`, nothing under `wip/` (R10).
- [ ] On the implementation's draft pull request, the `validate` log shows
      the exemption notice for `Cloud Integration Tests`. (R6)
- [ ] The pull request references koto#242 and closes it.

**Known limitations.** `--strict` makes a future tsuku warning on the recipe
a failure, which can happen only when the recipe or the tsuku pin changes.
The aggregate trusts cloud-integration's own `success`, which a fork reports
without testing storage. `tsuku validate` checks structure, not downloads;
the push-to-main install catches a wrong URL or checksum. Removing the
`|| echo` line is itself flagged by the workflow-reservation check for a
person to approve.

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

The requirements this design answers are R1 to R12 in Absorbed PRD above:
the recipe step must fail closed and name the recipe path (R1 to R4), the
aggregate must accept only `success` apart from a draft's cloud skip, name
that exemption, and name every rejected job (R5 to R7), the push path stays
as it is (R8), the rule must be testable outside Actions (R9), and the
change must keep to CI files, the check names, an unchanged cloud job and
literal `needs.<job>.result` expressions (R10 to R12).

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
  the one job it let through and why (R5 to R7).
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

### Decision 1: How the recipe step validates the recipe

Resolved inline.

The pull-request branch of `scripts/ci/tsuku-distributed-install.sh` needs a
command that exists, fails on a broken recipe, and can't quietly turn into a
pass again. `tsuku validate <file>` is that command in both tsuku versions in
play. It names `koto.toml` on failure, not `.tsuku-recipes/koto.toml`, so the
script has to print the path itself.

Key assumptions:

- `tsuku validate` keeps exiting non-zero for a file that isn't a recipe; the
  self-check is there to catch the release where it stops doing so.
- The runner can create a temporary file outside the work tree (`mktemp`
  under `$RUNNER_TEMP` or `/tmp`).
- Today's recipe produces no `--strict` warnings, so it passes as it is.

#### Chosen: Self-check, then `tsuku validate --strict`, failing closed

The pr branch first checks that `tsuku` is on PATH and that
`.tsuku-recipes/koto.toml` exists, so either gap fails with the recipe path
in the message rather than in tsuku's wording, and a missing tool can't pass
for a validator that rejected the junk file. It then writes a few bytes that
aren't TOML to a `mktemp` file outside the work tree, sets an EXIT trap that
removes it, and runs `tsuku validate` on that file. If tsuku exits 0, the
script prints `::error file=.tsuku-recipes/koto.toml::validator accepted a
non-recipe; .tsuku-recipes/koto.toml was not checked` and exits 1. Last it
runs `tsuku validate --strict .tsuku-recipes/koto.toml`; a non-zero exit
there prints `::error file=.tsuku-recipes/koto.toml::recipe validation
failed for .tsuku-recipes/koto.toml` and exits 1. Every failure line names
the recipe path. There is no `||` fallback, no `set +e`, and no
`continue-on-error` anywhere on the path.

This fails closed on all three ways the step can lie today (a wrong
subcommand, a missing tool, a validator that accepts anything), stays
offline, and needs no tool the runner doesn't already have.

#### Alternatives Considered

- **Validate only, without the self-check.** Simpler, but a future tsuku
  whose `validate` accepts every file would make the step green for a broken
  recipe again, which is the exact failure this design removes.
- **Install from the tree's recipe.** Exercises the release assets rather
  than the recipe's structure, needs the network and a download, and repeats
  what the push path already does.
- **A koto-side TOML schema check (python or yq).** Copies tsuku's recipe
  schema into koto, where it drifts from what tsuku actually accepts.

### Decision 2: Where the aggregate pass rule lives and how it's tested

Resolved inline.

The rule sits in an inline `run:` block of the `validate` job. It has to
accept cloud-integration `skipped` only on a draft pull request, say so when
it does, name every job it rejects, run outside Actions, and keep each
`needs.<job>.result` literal in the run text so the reservation guard still
sees all six jobs.

Key assumptions:

- `github.event.pull_request.draft` is the draft signal and is empty on a
  push.
- The reservation guard reads the `validate` job's step `run:` text, so
  arguments written there with literal `${{ needs.<job>.result }}` satisfy
  it.
- A new static-checks list entry needs a matching pin in
  `scripts/ci/run-suites_test.sh` and has to sit before
  `tsuku-distributed-install`.

#### Chosen: A script under `scripts/ci/` with its own test

`scripts/ci/check-needs.sh` takes `--draft true|false` and one `job=result`
argument per needed job. The script holds the six job names itself and
rejects a run that is missing one, repeats one, or names a job it doesn't
know, so a later edit that drops an argument from the workflow can't pass
silently. Every job must be `success`, except that
`cloud-integration=skipped` passes when `--draft true`. On that exemption the
script prints a `::notice::` line and, when `GITHUB_STEP_SUMMARY` is set,
appends a line to it; both name `Cloud Integration Tests` and say it is
exempt because the pull request is a draft. Any other result prints one
`::error::` line per rejected job, naming the job and its result, and the
script exits 1. The Check results step calls it with all six results written
as literal expressions, and computes the draft flag in the workflow, so the
script never reads a GitHub event payload. `scripts/ci/check-needs_test.sh`
runs the script over the full case matrix with no GitHub context.

Only a script can run and be tested outside Actions. Literal arguments keep
the reservation guard's check working unchanged, and computing the draft flag
in YAML keeps the test free of event JSON.

#### Alternatives Considered

- **Extend the inline YAML.** Can't run outside Actions, so the case matrix
  would be checked only by live pull requests.
- **Run cloud-integration on drafts, or stop skipping it.** Changes the job
  that uses secrets, which the reservation guard flags and R11 forbids,
  and puts secret-bearing runs on drafts.
- **A composite action or reusable workflow.** More machinery for a short
  rule, and it would still need a separate harness to test outside Actions.
- **Read `$GITHUB_EVENT_PATH` inside the script.** Ties the script to
  Actions and makes the test build event payloads.

### Decision 3: How the new test reaches CI

Resolved inline.

The aggregate-rule test has to run on pull requests. The static-checks job
already runs a list of small shell tests (`run-suites-test`,
`workflow-reservations-test`, `run-tests-test`), each a list entry pinned in
`run-suites_test.sh`.

#### Chosen: A new static-checks list entry, `check-needs-test`

`check-needs-test | pr,push | * | - | bash scripts/ci/check-needs_test.sh`,
inserted immediately before `tsuku-distributed-install`, which stays last.
The `static_names` pin in `scripts/ci/run-suites_test.sh` gains the name in
the same position for both events.

#### Alternatives Considered

- **Fold the cases into `run-suites_test.sh`.** That file tests the suite
  runner; mixing in the aggregate rule blurs what a failure there means.
- **Run the test as a step in the `validate` job itself.** A test that fails
  inside the gate it tests reports as a red gate with no separate signal, and
  it would only run at the end of every workflow.

## Decision Outcome

The two changes are independent, and together they make `validate` mean what
reviewers already read it as. The recipe step stops pretending: it uses the
validator that exists, proves the validator still rejects junk, and names the
recipe path when anything goes wrong, so a broken recipe turns static-checks
red and `validate` with it. The aggregate's rule moves out of inline YAML into
`scripts/ci/check-needs.sh`, where it accepts exactly one non-success result,
the draft skip of cloud-integration, and announces it in the job's own
annotations and step summary. A cancelled cloud run, or a skip on a ready
pull request or a push, now turns `validate` red and names the job.

Nothing about the cloud-integration job, the check names or branch protection
changes, so the release gate and required-check settings keep working as
they are. The one guard that reacts is the reservation check, which flags the
removed `|| echo` line under `scripts/ci/` for a person; that flag is the
intended effect of removing a weakening pattern, and the pull request says so.

Since this was written `validate` has gained a seventh needed job, `macos-build`
(#322), under the same rule and with no exemption. Where this document says six,
the job list in `scripts/ci/check-needs.sh` is the current one.

## Solution Architecture

### Overview

One script under `scripts/ci/` changes and two are added, the `validate`
job gains a checkout and a new Check results body, and one list entry plus
its pin in `scripts/ci/run-suites_test.sh` are added. No product code moves.

### Components

- `scripts/ci/tsuku-distributed-install.sh` (changed). The `pr)` branch
  becomes: check `tsuku` is on PATH and the recipe file exists; create the
  temp non-recipe and its EXIT trap; self-check the validator; `tsuku validate --strict
  .tsuku-recipes/koto.toml`. The `push)` branch and the `*)` branch are
  untouched. The header comment is updated to describe the new pr behavior.
- `scripts/ci/check-needs.sh` (new). The aggregate rule.
- `scripts/ci/check-needs_test.sh` (new). Runs `check-needs.sh` over the case
  matrix and checks exit codes and output lines. The matrix: all six
  `success` passes, draft or not, with no notice; cloud-integration
  `skipped` with `--draft true` passes with the notice and summary line;
  cloud-integration `skipped` with `--draft false`, and `cancelled` or
  `failure` with either flag, fail; each of the other five jobs at
  `failure`, `cancelled` and `skipped` fails and is named; two failing jobs
  are both named; a missing, repeated or unknown job and a missing `--draft`
  exit 2; the summary line goes to a temporary `GITHUB_STEP_SUMMARY` and is
  absent when that variable is unset.
- `.github/workflows/validate.yml` (changed). The `validate` job gains
  `permissions: contents: read` and an `actions/checkout@v4` step without
  persisted credentials, sparse to `scripts/ci` (the job has no checkout
  today, and the script lives in the tree), and its Check results step calls
  the script. The
  comment above the step is rewritten to describe the rule. No other job
  changes.
- `scripts/ci/static-checks.list` (changed). New entry `check-needs-test`
  before `tsuku-distributed-install`.
- `scripts/ci/run-suites_test.sh` (changed). `static_names` gains
  `check-needs-test` before `tsuku-distributed-install`.

### Key Interfaces

`check-needs.sh`:

```
Usage: scripts/ci/check-needs.sh --draft <true|false> <job>=<result>...
Exit: 0 all accepted; 1 a result was not accepted; 2 usage error
```

- `--draft` is required. Only the literal `true` turns the exemption on; any
  other value, including empty, means not a draft.
- Each `<job>=<result>` is one needed job. The accepted results are
  `success` for any job, and `skipped` for `cloud-integration` when the draft
  flag is true.
- Exemption output, both lines containing `Cloud Integration Tests`,
  `exempt` and `draft`:
  `::notice title=Cloud Integration Tests exempt::Cloud Integration Tests was skipped and is exempt because this pull request is a draft`
  and the same sentence appended to `$GITHUB_STEP_SUMMARY` when set.
- Failure output: one line per rejected job,
  `::error::<job> result was <result>; validate requires success`, then a
  closing line and exit 1. Every rejected job is listed, not just the first.
- The six expected job names live in the script. A job missing from the
  arguments, a job given twice, an unknown job name, an argument without
  `=`, or no `--draft` is a usage error, exit 2, which also fails the step.

Check results step:

```yaml
permissions:
  contents: read
steps:
- uses: actions/checkout@v4
  with:
    persist-credentials: false
    sparse-checkout: scripts/ci
- name: Check results
  run: |
    bash scripts/ci/check-needs.sh \
      --draft "${{ github.event_name == 'pull_request' && github.event.pull_request.draft }}" \
      tests=${{ needs.tests.result }} \
      static-checks=${{ needs.static-checks.result }} \
      debug-suites=${{ needs.debug-suites.result }} \
      msrv=${{ needs.msrv.result }} \
      release-suites=${{ needs.release-suites.result }} \
      cloud-integration=${{ needs.cloud-integration.result }}
```

On a push the draft expression evaluates to `false`, so a skipped cloud run
there is rejected. The job gets an explicit `contents: read`, as the `tests`
and `debug-suites` jobs already have, and the checkout keeps no credentials
and fetches only `scripts/ci`.

In the recipe step, tsuku's own output can quote text from the recipe, which
the pull request author controls. The script wraps the two `tsuku validate`
calls in `::stop-commands::<token>` and the matching resume line, with a
random token, so a recipe line beginning with `::`
can't act as a runner command.

### Data Flow

GitHub fills the six `needs.<job>.result` values (`success`, `failure`,
`cancelled` or `skipped`) and the draft expression into the step's command
line. The script compares them against the rule and writes annotations to
stdout, which Actions turns into check annotations, plus the summary line.
Its exit code is the step's, and the step's is `validate`'s. For the recipe,
`run-suites.sh` runs the list entry with `SUITE_EVENT=pr` on pull requests;
the script's exit code becomes the entry's, and a failed entry fails
static-checks, which `check-needs.sh` then rejects.

## Implementation Approach

The work is small enough for one pull request with three commits.

### Phase 1: Recipe step

Rewrite the `pr)` branch of `scripts/ci/tsuku-distributed-install.sh` and its
header comment. Check by hand: the real recipe passes; a branch copy of the
recipe holding text that isn't TOML fails and names
`.tsuku-recipes/koto.toml`; a stub `tsuku` that always exits 0 trips
`validator accepted a non-recipe`; a missing file and a missing `tsuku` both
exit non-zero; `git status` is clean afterwards.

Deliverables:
- `scripts/ci/tsuku-distributed-install.sh`

### Phase 2: Aggregate rule and its test

Add `scripts/ci/check-needs.sh` and `scripts/ci/check-needs_test.sh`, then the
list entry and its pin.

Deliverables:
- `scripts/ci/check-needs.sh`
- `scripts/ci/check-needs_test.sh`
- `scripts/ci/static-checks.list`
- `scripts/ci/run-suites_test.sh`

### Phase 3: Wire the workflow

Add the checkout step and replace the Check results body in the `validate`
job. Run `scripts/check-workflow-reservations.sh` against the base and
confirm it flags nothing beyond the intended lines: the removed `|| echo`
and the `exit` and brace lines of the new scripts, with no `|| true` or
`|| exit` fallback among them. Confirm with a diff that the
cloud-integration job is byte-for-byte the same.

Deliverables:
- `.github/workflows/validate.yml`

Verification on the pull request itself: opened as a draft, its `validate`
run shows the exemption notice and summary line; marked ready, the cloud job
runs and `validate` waits on it.

## Security Considerations

This design guards against accidents: a recipe that breaks, a validator that
changes, a workflow edit that drops a job. It doesn't defend against a
hostile pull request author. On a `pull_request` event the workflow file, the
new script, its test and the reservation check all come from the pull
request, so an author can rewrite any of them; human review is the control
for that, as it is for the inline rule today.

**Author-controlled recipe text.** The recipe step hands
`.tsuku-recipes/koto.toml` to `tsuku validate`. That is an offline parse:
nothing is downloaded and no recipe step runs. tsuku's error output can quote
recipe text, though, and a line beginning with `::` in the log is read as a
runner command (a forged annotation, an `add-mask`). The script wraps both
`tsuku validate` calls in `::stop-commands::` with a random token and resumes
command processing afterwards, so quoted recipe text stays plain log text.
The self-check's temporary file holds a fixed byte string the script writes
itself, sits outside the work tree, and is removed by an EXIT trap.

**What the validate job can do.** The job gets an explicit
`permissions: contents: read`, matching the `tests` and `debug-suites` jobs,
instead of inheriting the repository default. Its checkout sets
`persist-credentials: false` and is sparse to `scripts/ci`. The job uses no
secrets, and the cloud-integration job, the only one with secrets, is
unchanged. The values interpolated into the step's command line are GitHub's
job results (`success`, `failure`, `cancelled`, `skipped`) and a boolean
expression, never author-written text, so there's no expression-injection
path.

**A job left out of the rule.** The reservation check only greps the run text
for each `needs.<job>.result`; it can't tell whether every value reaches the
script. `check-needs.sh` therefore holds the six job names itself and exits 2
on a missing, repeated or unknown job.

**Weakening the rule later.** The reservation check flags a narrow set of
patterns (`|| echo`, `|| true`, `continue-on-error`, `permissions:` and
similar). It wouldn't flag, say, a change that adds `cancelled` to the
accepted results. The test and its list pin catch that change only if they
aren't edited in the same pull request. Review of `scripts/ci/` stays the
real control; requiring a code owner for those files is a repository
setting outside this change.

**Supply chain.** tsuku still arrives through the setup-tsuku action pinned
by commit SHA. The new checkout uses `actions/checkout@v4`, the reference
every other job in this workflow already uses.

**Data exposure.** No secret or token is read or written. The log, the
annotations and the step summary carry job names, results and tsuku's
messages about the recipe, which is already public in the repository.

**Residual risk, named rather than fixed here:**

- cloud-integration exits 0 when its R2 secrets are empty, which happens on
  fork pull requests. `validate` accepts that `success`, so a fork's cloud
  job can pass without running. This is a known limitation in Absorbed PRD and is
  called out in the pull request description; changing that job is out of
  scope.
- A re-run of an old workflow run reuses the event payload it was created
  with. Re-running a run from while the pull request was a draft applies the
  draft exemption again, even after the pull request is ready. The exemption
  notice in that run says what happened, and marking a pull request ready
  starts a new run whose cloud job does run.

## Consequences

### Positive

- A broken recipe turns a pull request red with the recipe path named,
  where today it has never been checked at all.
- `validate` rejects a cancelled cloud run, and a skipped one outside a
  draft, and says which job and why.
- The rule has a test that runs on every pull request, so a later edit that
  weakens it fails in CI rather than in production.
- The draft exemption is visible in the run's own output instead of being
  inferred from the absence of a failure.

### Negative

- `--strict` makes any future tsuku warning on the recipe blocking.
- The `validate` job now checks out the repository, adding a few seconds to
  the end of every run.
- Removing `|| echo` from a script under `scripts/ci/`, and adding new
  scripts there whose lines hold `exit` or braces, plus the new `permissions:` line, trips the reservation
  check, so this pull request needs a person to accept those flags.
- A fork pull request still reports cloud-integration as success without
  secrets; this design doesn't change that.

### Mitigations

- A new `--strict` warning is a one-line recipe fix or a deliberate removal
  of `--strict` in review; either is visible in the diff.
- The checkout is shallow and the job does nothing else, so its cost stays
  small next to the jobs it waits on.
- The pull request description explains the reservation flag, so the
  reviewer can accept it knowingly.
- The fork case is recorded in the known limitations above and stays out of
  scope here.
