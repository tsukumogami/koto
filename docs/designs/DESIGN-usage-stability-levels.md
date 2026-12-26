---
schema: design/v1
status: Draft
problem: |
  koto decides whether a classifier answer may steer a run by taking the lowest
  of the user's mode, the repository's mode and the mode an author wrote on each
  answer. No part of that says whether a use has been proven, the rule is applied
  in several places, and a check that is only being recorded still runs as a gate
  that can hold the state. A level per use needs one rule for what runs and acts,
  a place to run trials where they can't touch the run, and a compiled form that
  released versions of koto read safely.
upstream: docs/prds/PRD-usage-stability-levels.md
---

# DESIGN: Stability levels for classifier uses

## Status

Draft

## Context and Problem Statement

koto can hand two kinds of decision to a classifier, which its code calls the
decider. A routing question is an evidence field with a `decider` block: when a
state would stop for the agent, `consult_at_stop` in `src/engine/decider.rs` asks
the classifier first and may submit its answer as evidence. A check is a gate of
type `decider-check` whose criteria are graded by `CliCheckEvaluator` in
`src/cli/check_evaluator.rs`; a failed criterion can block the state, and a
criterion with no verdict holds the state until the agent answers it.

Whether an answer acts comes from `effective_mode`, the lowest of the user's
mode, the repository's mode and the mode the author wrote on that answer. Checks
have their own version, `effective_check_mode`. Nothing in either says whether
the use as a whole has been proven. The PRD asks for that: each use is `stable`
or `experimental`, a use that says nothing is experimental, and a user accepts
stable uses only (the default), both, or none. An experimental use must leave
the run exactly as it would have been, apart from up to two seconds of time.

Four things in today's code stand in the way.

- **A recorded check is still a gate.** A `shadow` criterion goes through the same
  evaluation as a `veto` one. It adds a gate result, an attempt number and a
  finding, it puts the state in `pending` when there's no verdict, and a
  `{{KEY}}` it can't resolve stops the run. None of that may happen for a trial.
- **Trials would share limits with proven uses.** One budget of four calls per
  `koto next` (`ConsultBudget`) and one `decider.lock` serve everything. A trial
  that spends the budget, or holds the lock during a slow call, would keep a
  stable use from being asked.
- **The waits add up.** A check waits up to 17 seconds for the lock, its
  extraction command may take 30, and each criterion may take two calls of two
  seconds. `run_shell_command` takes whole seconds, and after a kill it waits up
  to five more for the process group.
- **Released versions read our output.** A session's compiled template and log
  can be picked up by an older koto, whose user may have set `auto`. It must not
  ask, or act on, a use whose level it can't see.

The records have a gap too. The classifier's answer and the agent's decision are
exported as two records that a reader has to join, and a use that was never asked
leaves no trace.

## Decision Drivers

- **D1. A trial can't change a run.** This should follow from where trials run,
  not from a condition repeated at each place a gate result is used.
- **D2. One rule.** What runs and what acts is computed by one function from the
  setting, the level and the answer's own mode.
- **D3. An upgrade never lets more through.** No old setting and no template
  without a level may cause a request or an action that didn't happen before.
- **D4. Old versions stay safe.** koto 0.12.2, 0.59.1 and the latest release
  refuse or ignore a use that names a level. A session the new koto started can
  be continued by them without a request for such a use.
- **D5. Templates without a level compile to the same bytes and hash.** Every
  running session and every stored piece of evidence depends on that.
- **D6. One hard limit.** All trials in one `koto next` share 2,000 ms, which
  covers the lock wait, the extraction command, the calls and any retry.
- **D7. Stable uses are as they were.** They keep today's waits, retry and
  handover to the agent, and never lose a call or a lock to a trial.
- **D8. Existing names stay, and new ones don't say "decider".** The one new
  exported attribute is `koto.classifier.stability`.
- **D9. A stable use can do what it says.** A stable use holding an answer that could
  never act is refused when the template compiles, with the reason.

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
