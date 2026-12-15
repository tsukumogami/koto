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

The pr branch first checks that `.tsuku-recipes/koto.toml` exists, so a
missing file fails with the path in the message rather than in tsuku's
wording. It then writes a few bytes that aren't TOML to a `mktemp` file
outside the work tree, sets an EXIT trap that removes it, and runs
`tsuku validate` on that file. If tsuku exits 0, the script prints
`validator accepted a non-recipe` and exits 1. Last it runs
`tsuku validate --strict .tsuku-recipes/koto.toml`. Any non-zero exit there,
or `tsuku` missing from PATH, prints
`::error file=.tsuku-recipes/koto.toml::recipe validation failed for
.tsuku-recipes/koto.toml` and exits 1. There is no `||` fallback, no
`set +e`, and no `continue-on-error` anywhere on the path.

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
argument per needed job. Every job must be `success`, except that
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
  that uses secrets, which the reservation guard flags and the PRD forbids,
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

## Solution Architecture

### Overview

Two shell scripts change or appear under `scripts/ci/`, one workflow step
changes, and one list entry plus its pin are added. No product code moves.

### Components

- `scripts/ci/tsuku-distributed-install.sh` (changed). The `pr)` branch
  becomes: check the recipe file exists; create the temp non-recipe and its
  EXIT trap; self-check the validator; `tsuku validate --strict
  .tsuku-recipes/koto.toml`. The `push)` branch and the `*)` branch are
  untouched. The header comment is updated to describe the new pr behavior.
- `scripts/ci/check-needs.sh` (new). The aggregate rule.
- `scripts/ci/check-needs_test.sh` (new). Runs `check-needs.sh` over the case
  matrix and checks exit codes and output lines.
- `.github/workflows/validate.yml` (changed). The `validate` job gains an
  `actions/checkout@v4` step (the job has no checkout today, and the script
  lives in the tree), and its Check results step calls the script. The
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
- A missing argument, an argument without `=`, or no `--draft` is a usage
  error, exit 2, which also fails the step.

Check results step:

```yaml
- uses: actions/checkout@v4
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
there is rejected.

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
job. Run `scripts/check-workflow-reservations.sh` against the base to confirm
it flags only the removed `|| echo` line, and confirm with a diff that the
cloud-integration job is byte-for-byte the same.

Deliverables:
- `.github/workflows/validate.yml`

Verification on the pull request itself: opened as a draft, its `validate`
run shows the exemption notice and summary line; marked ready, the cloud job
runs and `validate` waits on it.

## Security Considerations

**Author-controlled input.** The recipe step now hands
`.tsuku-recipes/koto.toml`, which a pull request author controls, to
`tsuku validate`. That is an offline parse: nothing is downloaded and no
recipe step runs, so a hostile recipe can at most make the parse fail, which
fails the step. The self-check's temporary file holds a fixed byte string the
script writes itself, sits outside the work tree, and is removed by an EXIT
trap on every exit path.

**Execution in the validate job.** The `validate` job gains a checkout and
runs `scripts/ci/check-needs.sh` from the pull request's tree. On a
`pull_request` event the workflow file already comes from the pull request,
so an author could rewrite the inline rule today; moving it into a script
adds no new reach. The job has no secrets and no write token, and the
cloud-integration job, the only one with secrets, is unchanged. The values
interpolated into the step's command line are GitHub's job results (`success`,
`failure`, `cancelled`, `skipped`) and a boolean expression, never
author-written text, so there's no expression-injection path. A later edit
that weakens the script or the recipe step adds or removes a line the
reservation check matches under `scripts/ci/`, which routes it to a person.

**Supply chain.** tsuku still arrives through the setup-tsuku action pinned by
commit SHA. The new checkout uses `actions/checkout@v4`, the reference every
other job in this workflow already uses. No new tool or download is added.

**Data exposure.** None. The script prints job names and results, which are
already public on the repository's checks page.

**Residual risk.** A tag-pinned checkout action, as elsewhere in the file, and
the existing fork limitation (cloud-integration reporting success without
secrets) remain. Neither is introduced or widened here, and neither needs
escalation.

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
- Removing `|| echo` from a script under `scripts/ci/` trips the reservation
  check, so this pull request needs a person to accept that flag.
- A fork pull request still reports cloud-integration as success without
  secrets; this design doesn't change that.

### Mitigations

- A new `--strict` warning is a one-line recipe fix or a deliberate removal
  of `--strict` in review; either is visible in the diff.
- The checkout is shallow and the job does nothing else, so its cost stays
  small next to the jobs it waits on.
- The pull request description explains the reservation flag, so the
  reviewer can accept it knowingly.
- The fork case is recorded in the PRD's known limitations and stays out of
  scope here.
