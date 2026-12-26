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

### Decision 1: How a level is stored in a compiled template

Resolved inline.

An author writes `stability: stable` or `stability: experimental` inside a
`decider` block, or on a criterion of a `decider-check`. The compiler has to turn
that into something the new koto can read and that released versions can load
without asking about the use. Older versions matter because the compiled template
is stored with the session: koto 0.59.1 or 0.62.1 may continue a session the new
koto started, with a user whose old setting is `auto`. Those versions ignore keys
they don't know. A field added next to `mode: auto` would be dropped and the
answer would act.

Key assumptions:

- An older koto returns early, before any request, when every answer of every
  question on a state has the mode `off`. This holds in 0.59.1 and 0.62.1
  (`consult_at_stop`).
- An older koto loads a check whose `criteria` list is empty. It refuses only a
  check with no spec at all. The plan tests both with the real binaries.

#### Chosen: Older koto sees the use as switched off

For a question that names a level, every answer is compiled with the mode `off`.
The level goes in a new optional field, `stability`, on `FieldDecider`, and an
answer the author marked `never` also gets a new optional flag, `never: true`. The
flag is needed because `never` ranks above `off` in older versions, so leaving
the mode as `never` would make them ask the question.

For a check, criteria that name a level go in a new optional list, `levelled`, on
`DeciderCheckSpec`. The existing `criteria` list keeps only those that name none.
An older koto then grades the unnamed ones as it always did and never learns
about the rest. If none are left, it runs the extraction command, asks nothing
and passes.

A template that names no level writes neither field, so its bytes and hash don't
change. The declaration hash that ties evidence to a question already leaves
modes out, and it leaves the level out too. Evidence gathered while a use is
experimental still counts when somebody considers making it stable.

The same step adds the compile errors for levels; the list is under Key
Interfaces.

#### Alternatives Considered

**Add only a `stability` field and keep the modes**: the smallest change to the
schema. Rejected because an older koto drops the field and sees `auto` or
`shadow`, so it asks and may act (D4).

**Raise the compiled format's version so that older koto refuses it**: simple,
and nothing could be misread. Rejected because the whole session would then stop
on the older version, for a use that could have been skipped. The PRD asks that
the run goes on.

**Keep levels in a separate map beside the state**: leaves both structures
untouched. Rejected because the entries would still need `off` modes, and the
level would sit away from the use it describes, so two places could disagree.

### Decision 2: Where the rule for running and acting lives

Resolved inline.

Three inputs matter: the user's setting after every place has been counted, the
use's level, and the mode the author wrote on the answer. Today the setting is
resolved in `src/config/resolve.rs`, questions apply `effective_mode` and checks
apply `effective_check_mode`. The old setting also has to keep working, and never
let more through than before.

Key assumptions:

- `decider.api_key`, `decider.endpoint` and `decider.timeout_ms` keep their names
  and their rule that a key only goes to an endpoint set in the same place.

#### Chosen: Resolve to one setting, then one function for uses

`resolve_decider` turns old and new values into one `ClassifierSetting`, ordered
`None < Stable < Experimental`. Nothing after it sees an old mode. The steps are:

1. Take the environment's new value if there is one. If the environment also has
   an old value that is `off` or unrecognized, the result is `none`.
2. Otherwise, if the environment has an old value, translate it (`off`, `shadow`
   and anything unrecognized give `none`, `auto` gives `stable`) and take the
   lower of that and the user file's new value, when it has one.
3. Otherwise take the user file's new value, or its old value translated, or
   `stable` when it has neither.
4. Lower the result to the repository's new value, or, when it has none, to its
   old value translated. A repository's `auto` lowers nothing.

An unrecognized new value counts as `none` in its place, with a warning. An empty
variable counts as unset. The 28 rows of the PRD's settings table are the tests
for these steps.

One pure function, `use_policy(setting, level)`, then answers `NotAsked`,
`Record` or `Act`. It is the only place where the setting meets a level:

| Setting | Stable | Experimental, or no level |
|---|---|---|
| `none` | `NotAsked` | `NotAsked` |
| `stable` | `Act` | `NotAsked` |
| `experimental` | `Act` | `Record` |

A second small function gives the mode of one answer from that policy. Under
`Act` it is `never` for an answer marked so and `auto` otherwise. Under `Record`
it is `shadow`, except that a declared `never` stays `never` and a declared `off`
stays `off`. So a question without a level whose author switched every answer off
is still not asked. The existing evaluation, threshold and routing code reads
those modes as it does today, and `koto.decider.mode` keeps its meaning. For a
criterion, `Act` gives `veto` and `Record` gives `shadow`.

`effective_mode`, `effective_check_mode` and `DeciderPolicy`'s pair of modes are
removed, so no second rule is left.

#### Alternatives Considered

**Translate levels into modes and keep the current rule**: a stable use becomes
`auto`, an experimental one `shadow`, and the setting becomes a mode. Rejected
because a mode can't express the default. `auto` for the user means both that
stable answers act and that `shadow` answers are asked, so experimental uses
would run on the `stable` setting.

**Remove uses that don't run from the template before the tick**: opted-out users
already get this for checks. It would leave the engine with no rule at all.
Rejected for questions, because `koto next` serves a field's and its values'
descriptions from the `decider` block (`src/cli/next_types.rs`), and an agent
that has to answer still needs them. It is kept for checks.

### Decision 3: Where a trial runs in a tick

Resolved inline.

A trial may add time and nothing else. A trial question is close to that today:
a consultation whose answers can't act leaves the state to stop as it would have.
A trial check isn't, because a check is a gate. Even one that passes creates an
attempt number, and the response reports attempts.

Key assumptions:

- No transition can read a decider check's output. The compiler refuses it today
  with `E-DECIDER-CHECK-ROUTE`, and that stays.

#### Chosen: Trial checks run beside the gates, not as gates

Before the tick, the template view the engine works from is filtered by the
setting. Each check keeps only the criteria whose policy is `Act`. A check left
with none is dropped, as every check is today for a user who isn't opted in. So
the engine sees the same gates on `stable` and on `experimental`.

When a state's gates have settled, and before the engine resolves its
transitions, it calls a new method on the decider port, `trial_checks(state)`. The
port grades the state's experimental criteria and returns only `decider_checked`
payloads, which the engine appends. There is no gate result, no finding, no
`gate_evaluated` event, no attempt and no handover to the agent, because the
method has no way to return one. A check the user has overridden on this visit is
skipped, as it is today.

A check with both kinds of criteria runs its extraction command once. The stable
criteria are graded first, inside the gate, and the evaluator keeps the output for
the rest of that state so the trial criteria can use it.

Trial questions stay in `consult_at_stop`, with the port told which kind of
consultation this is. All questions on a state have the same policy, since the
compiler refuses a state that mixes stable with experimental or unnamed ones.

Four side effects are removed as well, because each could reach the response or
stop the run. A trial's extraction command isn't recorded with the tick's command
outcomes, which feed the hint about a missing program. A `{{KEY}}` its command
can't resolve is recorded as `extraction_failed`. An unreadable log is passed
over. And a trial record that can't be appended is a warning on standard error
rather than a failed tick.

#### Alternatives Considered

**Keep trial criteria in the gate and make them never block**: the smallest
patch, close to today's `shadow`. Rejected because each effect of a gate result
would need its own exception (attempts, `pending`, findings, refused
substitutions), and a new effect added later would leak by default (D1).

**Run trials after the response has been printed, in a separate process**: the
run would lose no time at all. Rejected because the state may have moved on, the
extraction command would read a changed working directory, and every `koto next`
would leave a process holding the user's key. It is the option to return to if
two seconds turns out to be too much.

### Decision 4: How the trials' time is limited

Resolved inline.

All trials in one `koto next` share a hard limit of 2,000 ms that covers
everything they add. When it runs out the run goes on, and an extraction command
still running is ended with the processes it started. Stable uses keep today's
waits and can't lose a call, the lock or time to a trial, even one in another
process.

Key assumptions:

- A call takes under 400 ms at the 95th percentile, as the authoring guide says.
  Four calls, today's cap, then leave about 400 ms for the lock and the command.

#### Chosen: A shared time account, with its own lock and call budget

A `TrialAccount` is created once per command and shared by the port and the check
evaluator. It holds the time left, a budget of four calls and the unit budget for
trials that grade units, both the same size as today's. Each piece of trial work
opens a span on the account, and closing it subtracts the time that passed. Work
outside a span isn't counted, so a stable use or an ordinary gate between two
trials costs them nothing.

Inside a span, every wait is given the time left:

| Step | Today, for every use | For a trial |
|---|---|---|
| Waiting for the lock | questions don't wait; checks up to 17 s at the default timeout, 60 s at most | up to the time left |
| Extraction command | the check's `timeout`, 30 s by default | the shorter of `timeout` and the time left |
| Ending the command | up to 5 s for its group, then no bound on reading its output | 100 ms for the processes, then 100 ms for the output |
| One call | `decider.timeout_ms`, 2 s by default | the shorter of `timeout_ms` and the time left |
| Retry | checks retry once, with a full timeout | once, only if time is left |
| Reading context keys | may fetch from cloud storage | this machine's copy only |
| Sending queued run records | before a command, a call or a wait | not done during trial work |

A step isn't started with less than 50 ms left. The worst case for one
`koto next` is then 2,000 ms, plus up to 200 ms for ending a command, plus a few
writes to local files. It is the same for one trial or twenty, in one state or
several. A state with many trials or a slow provider leaves some of them recorded
as not asked.

The lock is a new file, `classifier-trial.lock`. A stable use takes `decider.lock`
as it does today and never waits for a trial. The two locks are never held
together. An extraction command that a stable criterion needs runs under the
gate, keeps today's limits and isn't counted.

To end a command, koto needs to find processes that have left its group. On Linux
it makes itself a child subreaper while the command runs, as the background
runner already does, and notes its descendants before it starts the command.
When time runs out it kills the group and every descendant that wasn't there
before. On macOS it can only kill the group, which is also today's limit there.

#### Alternatives Considered

**A shorter limit per use**: easy to explain, with no shared state. Rejected
because the delay grows with the number of trials, so nobody can say what opting
in costs (D6).

**One lock, with trials giving way to stable uses**: keeps a single file.
Rejected because a call in flight can't give way. A stable check would wait for
it, and a stable question, which doesn't wait, would go unasked (D7).

**Run trials in parallel within the limit**: more would fit. Rejected for now
because the provider client, the budgets and the evaluator are all single-threaded,
and today's cap already fits one after another.

### Decision 5: How a trial is recorded

Resolved inline.

The exported records have to carry each use's level, put the classifier's answer
on the record of the agent's decision, and tell "wasn't asked in time" from "gave
no answer". Only one new exported attribute is allowed. Older versions have to
keep reading the log.

Key assumptions:

- An older koto turns an event it can't read into `EventPayload::Unknown` and goes
  on. 0.59.1 and 0.62.1 have a test for that, and 0.12.2 predates these events.

#### Chosen: The level on every record, and new values of existing attributes

The three event types, `decider_consulted`, `decider_checked` and
`decider_fallback`, gain an optional `stability`. A use without a level is written
as `experimental`, and an event written before this change reads the same way.
Every exported record about a use carries the level as
`koto.classifier.stability`, including `decider_field`, `decider_answered` and
`decider_check_answered`.

`decider_answered`, the record of the agent's decision, gains
`koto.decider.answer`: the value the consultation's own record has, computed by
the same `ledger_column` function. It is a declared value, `below_threshold`,
`escape` or `no_answer`.

A use that wasn't asked is recorded with a new value of an existing attribute:

- A criterion's `decider_checked` has the outcome `unanswered` and the reason
  `not_asked_in_time`, or `cap_spent` (`unit_limit` for units) when the calls ran
  out. Those last two reasons exist.
- A question's `decider_consulted` has the new outcome `not_asked`, with the reason
  `not_asked_in_time` or `cap_spent`. `koto.decider.answer` is then `not_asked` on
  it and on the agent's record, which carries the reason too.

A trial that waited for the lock until time ran out is `not_asked_in_time`, and so
is one whose extraction command used the time up. One that was asked and timed out
has the existing outcome `error` and the answer `no_answer`, or the reason
`provider_error`.

A question recorded as not asked isn't asked again on that visit. A criterion may
be, by a later `koto next`, and the later record stands. A trial criterion that
was asked and got no verdict isn't asked again for the same input on that visit,
so a provider that is down doesn't cost a call on every tick.

#### Alternatives Considered

**A new attribute for "not asked"**: clearest for a reader. Rejected because the
PRD allows one new exported attribute, and `koto.decider.reason` already lists why
there's no verdict, with `busy` and `cap_spent` among the values.

**Use `koto.decider.mode` for the level**: no new attribute at all. Rejected
because it says how an answer was treated. A `never` answer has the same mode in a
stable and an experimental use.

**Record nothing for a use that wasn't asked**: less to write. Rejected because
the trial's figures would then be biased towards fast calls with nothing to show
it, and a reader couldn't tell a skipped trial from one that was switched off.

## Decision Outcome

Each use carries a level in the compiled template, stored so that an older koto
sees the use as switched off. The settings, old and new, resolve to one value
before anything else runs, and one function of that value and the level says
whether a use isn't asked, is recorded, or acts. A stable use then follows
today's path, with today's waits, retry and handover to the agent. The
confidence threshold and the ban on routing to a terminal state, a transition
that needs confirmation or one that depends on a gate hold for it as they do for
an `auto` answer now, both when the template compiles and when it runs.

An experimental use takes a separate path. Experimental criteria are taken out of
the gates the engine sees and graded beside them, through a method that can only
return records. Experimental questions are asked at the same point as today and
their answers can't act. All of it draws on one account per command: 2,000 ms,
four calls, and a lock file of its own. When the account is empty the remaining
trials are recorded as not asked and the run goes on.

Every record about a use carries its level. The record of the agent's decision
also carries what the classifier said, so a maintainer reads one line instead of
joining two. A trial check has no agent's decision to sit beside: its record names
the visit, and a reader compares the verdict with what happened next there. That
is weaker evidence, and the documentation says so.

The pieces support each other. Because the compiled form shows older versions an
unasked use, there's no version check anywhere. Because the gates are the same on
`stable` and `experimental`, the promise that a trial changes nothing needs no
exceptions. And because trials have their own lock and budget, a proven use
behaves the same whether or not the user helps with trials.

What this costs: a trial check's verdict isn't compared with an agent's, some
trials go unasked on slow days, and `experimental` adds up to about two seconds to
a command that reaches a trial. On the day it ships no use is stable, so the
default setting asks nothing.

## Solution Architecture

### Overview

```
 user file, environment, repository file
        | resolve_decider: old and new values -> ClassifierSetting
        v
 use_policy(setting, level) -> NotAsked | Record | Act
        |
        +-- Act ----> today's path
        |             check: a gate; question: consult_at_stop, may route
        |             decider.lock, today's budgets and waits
        |
        +-- Record -> trial path
                      check: port.trial_checks, beside the gates
                      question: consult_at_stop, never routes
                      classifier-trial.lock, TrialAccount
        |
        v
 session events -> decider ledger, run journal (level on every record)
```

### Components

**`koto-session-reader`** (the crate that holds the shared types)

- `src/template/decider.rs`: the enum `Stability { Stable, Experimental }`,
  `FieldDecider.stability`, `DeciderAnswer.never`, and accessors that give a
  field's level (experimental when absent) and whether an answer is `never` in
  either form.
- `src/template/decider_check.rs`: `DeciderCheckSpec.levelled`, and one iterator
  over all criteria with their levels. The limit of criteria per state counts both
  lists.
- `src/decider/stability.rs` (new): `ClassifierSetting`, `UsePolicy`,
  `use_policy`, and the functions that give an answer's and a criterion's mode.
- `src/decider/record.rs`, `src/decider/check.rs`: the optional `stability`, the
  outcome `not_asked`, and the reasons `not_asked_in_time` (both kinds) and
  `cap_spent` (new for questions).

**Compiler**

- `src/template/compile.rs`: `SourceDecider` and the criterion parser accept
  `stability`; `lower_decider` and `compile_decider_check` write the compiled form.
- `src/template/types.rs`: the new checks, in `validate_deciders`.

**Settings**

- `src/config/mod.rs`, `src/config/validate.rs`, `src/config/resolve.rs`: the key
  `classifier.stability` in user and repository files, `KOTO_CLASSIFIER_STABILITY`,
  and the steps of Decision 2. `DeciderSettings::opted_in` is true when the setting
  isn't `none` and the key and endpoint pass today's rules. `koto config get` and
  `list` print the resolved setting.
- `scripts/run-evals.sh` and the scripts that clear the old variables clear the new
  one too.

**Running uses**

- `src/cli/check_evaluator.rs`: `without_checks` becomes `for_setting(template,
  setting)`, which keeps the acting criteria and returns the experimental ones by
  state. The evaluator gains `trial_checks`.
- `src/cli/trial.rs` (new): `TrialAccount` and its spans, and the trial lock.
- `src/cli/decider_port.rs`: a trial consultation waits for the trial lock, reads
  context from the local copy and uses the account.
- `src/engine/decider.rs`: the mode of each answer comes from `use_policy`; trials
  have their own counter; `DeciderPort` gains `trial_checks`.
- `src/engine/advance.rs`: calls `trial_checks` once per state per command, after
  the gates settle, also in a state whose gates were all filtered out.
- `src/action.rs`: `run_shell_command_within`, described below.
- `src/decider/jev.rs` and the `Decider` trait: `decide_within(request, limit)`.
  The default method calls `decide`, so stand-ins keep working.
- `src/session/context.rs`: `get_local`, which on a cloud-backed store reads only
  this machine's copy, as `read_events_local` does for the log.

**Records**

- `src/telemetry/mod.rs`: the level on the six record kinds, and the classifier's
  answer on `decider_answered`.
- `src/decider/report.rs`: `ledger_column` gains `not_asked`, which the report
  leaves out of its paired counts. Its advice says "make the use stable" and that
  a maintainer decides.

### Key Interfaces

**Template source**

```yaml
accepts:
  verdict:
    type: enum
    values: [proceed, stop]
    decider:
      stability: stable
      answers:
        proceed: "The change is ready"
        stop: { description: "The change isn't ready", mode: never }
```

A criterion takes the same key beside its `rule_id`. With a level, an answer's mode
may only be `never`, and a criterion may not have a `mode`.

**Compiled form** of that field, showing what differs from a field without a level:

```json
{"stability": "stable",
 "answers": {"proceed": {"mode": "off", "threshold": 0.9},
             "stop": {"mode": "off", "never": true, "threshold": 0.9}}}
```

**What the compiler refuses.** The first group exists today and applies to any
answer that could act. It now covers the answers of a stable question, and the
remedy says to mark the answer `never` or call the use experimental.

| Code | Refuses | New |
|---|---|---|
| `E-DECIDER-FLOOR` | an acting answer whose transition leads to a terminal state, needs confirmation, or also tests a gate | no |
| `E-DECIDER-ESCAPE-ROUTED` | a transition on the escape value | no |
| `E-DECIDER-SIBLING-REQUIRED` | a required field without a `decider` beside one that has it | no |
| `E-DECIDER-ANSWERS` | answers that don't match the field's values | no |
| `E-CLASSIFIER-STABILITY` | any level but `stable` and `experimental`; a level beside `off`, `shadow`, `auto` or a criterion's `mode`; a state that mixes stable questions with others | yes |
| `E-CLASSIFIER-NEVER-ACTS` | in a stable question, an answer not marked `never` that no conditional transition accepts, or every answer marked `never` | yes |

A transition whose `when` doesn't name the field counts as accepting any answer,
because it may match on other evidence. Two cases can still only be caught when
the workflow runs, as today: a `when` that reaches the field as `evidence.<field>`,
and an answer that matches several transitions. The answer then doesn't act and
the agent decides.

**Running a command within a limit**

```rust
/// Run `command` for at most `limit`. When the limit passes, SIGKILL its process
/// group and, on Linux, every process this one gained as a descendant since the
/// start, then return within 200 ms.
pub fn run_shell_command_within(
    command: &str, working_dir: &Path, limit: Duration, env: &CommandEnv,
) -> CommandOutput
```

It doesn't call `telemetry::flush`. A command that exits but leaves a process
holding its output open is treated as one that ran out of time.

**The warning.** With `none` in effect and a key set, `koto next` prints one line,
once, if the command was in a state that holds a use:

```
warning: decider.mode = "shadow" in user config now turns the classifier off, so its key isn't used; set classifier.stability to stable or experimental to turn it on
```

When a new value gave the `none`, the line names that value and its place instead.

**Exported records.** A question the classifier wasn't allowed to decide, on the
agent's record:

```json
{"kind":"decider_answered","koto.seq":14,"koto.visit.seq":9,"koto.state":"review","koto.decider.field":"verdict","koto.decider.agent_answer":"stop","koto.decider.answer":"proceed","koto.classifier.stability":"experimental","koto.decider.consulted_seq":12}
```

An experimental criterion's record, and what came next on the same visit (common
fields left out). A reader matches them on `koto.session.id` and
`koto.visit.seq`:

```json
{"kind":"decider_checked","koto.seq":22,"koto.visit.seq":17,"koto.state":"implement","koto.check":"comments","koto.rule.id":"comment_reason","koto.decider.mode":"shadow","koto.decider.outcome":"fail","koto.decider.confidence_bp":9500,"koto.decider.blocked":false,"koto.decider.attempts":1,"koto.decider.latency_ms":640,"koto.classifier.stability":"experimental"}
{"kind":"evidence_field","koto.seq":25,"koto.visit.seq":17,"koto.state":"implement","koto.evidence.field":"result","koto.evidence.value":"done"}
```

Here the classifier would have failed the comments and the agent went on. That
isn't an agent saying the comments were fine; nobody asked it.

### Data Flow

One `koto next` on the `experimental` setting:

1. koto loads the configuration and resolves the setting, then loads the template
   and filters its checks. With no key, or on `none`, there is no provider and no
   port, as for an opted-out user today.
2. In each state it reaches, the engine runs the gates. A stable criterion is
   graded there under `decider.lock`.
3. The engine calls `trial_checks`. If time is left, the evaluator opens a span,
   uses the output the stable criteria already produced or runs the command,
   waits for the trial lock, reads the log, and grades each experimental criterion
   it has no record for. The engine appends the records.
4. If the state would stop for the agent and declares a question, `consult_at_stop`
   asks. For a stable question that is today's path. For an experimental one the
   port opens a span and waits for the trial lock, and the engine records the
   result and stops as it would have.
5. A trial that finds the account empty is recorded as not asked, without taking
   the lock. When another process then records a real consultation for the same
   visit, that one is used for the agent's record.
6. When the agent answers, `decider_answered` is written from the visit's
   consultation, whatever the setting is by then.

## Implementation Approach

The work lands in one pull request, because the parts aren't safe alone: a level
that compiles before the setting exists would mean nothing, and the setting
without the trial path would let a recorded check hold a state. Each phase is one
or more commits with its tests.

### Phase 1: The level in templates

The types, the source syntax, the compiled form and the compile errors.
Deliverables:

- `Stability`, `FieldDecider.stability`, `DeciderAnswer.never` and
  `DeciderCheckSpec.levelled` in `koto-session-reader`
- the parser and validation changes, with a test for each refusal
- a test that every existing fixture compiles to the same bytes and hash

### Phase 2: The setting and the rule

Depends on phase 1. It starts with a test that fails on today's code: with an old
`shadow` and a key, nothing is asked and nothing acts.
Deliverables:

- `ClassifierSetting`, `use_policy`, and the removal of the two older rules
- resolution, configuration commands and the warning, with one test for each row
  of the PRD's settings table
- existing tests that relied on `auto` or `veto` without a level now name
  `stability: stable`

### Phase 3: The trial path

Depends on phase 2.
Deliverables:

- `TrialAccount`, the trial lock, `run_shell_command_within`, `decide_within` and
  `get_local`
- `for_setting` and `trial_checks`, and trial consultations in the port
- the outcome `not_asked` and the new reasons
- tests that compare the visited states and responses on both settings, for a
  slow provider, a held lock, a slow command and all three together, and that no
  process is left behind

### Phase 4: Records and the report

Depends on phase 3.
Deliverables:

- `koto.classifier.stability` on six record kinds, `koto.decider.answer` on
  `decider_answered`, and the updated allow-lists and golden journal
- the report's `not_asked` column and wording

### Phase 5: Documentation, skills and evals

Depends on phases 1 to 4.
Deliverables:

- `docs/guides/decider-authoring.md` and `docs/guides/cli-usage.md`
- `docs/reference/` pages `error-codes.md`, `run-journal.md`, `signal-contract.md`
  and `session-feed.md`, and `docs/workspace-layout.md`
- the koto-author, koto-user and koto-adhoc skills; koto-author evals 9 and 10
  rewritten, koto-user evals 15 and 17 reworded, and one new eval
- the changelog entry, which is also the release-note text. Both it and the guide
  say what a key alone now sends, what changes for someone with an old setting and
  how to get trials back, how to turn everything off for good and for one command,
  and why the setting says "classifier" while the block is `decider:`

### Phase 6: Older versions and the sample run

Depends on phases 1 to 4.
Deliverables, with their output shown in the pull request:

- real binaries of 0.12.2, 0.59.1 and the latest release given templates with a
  level, with a key and `KOTO_DECIDER=auto`, against a stand-in that counts
  requests
- 0.59.1 and the latest release continuing a session the new koto started, with
  the old setting at `shadow` and then `auto`
- a sample workflow with a stable question, an experimental question and a check
  without a level, run at each setting

## Security Considerations

The change alters when workflow text leaves the user's machine and when an answer
from outside steers a run. It adds no dependency, no new kind of data and no new
place to send it.

**A key alone now turns stable uses on.** Until now a key did nothing without a
mode. After this change a user with a key, and no other setting, sends the
declared inputs of stable uses to the provider and lets the answers act. No
template has a stable use on the day this ships, so the first request comes with
a later template update, not with the upgrade. That delay is a risk of its own,
because the user isn't told at that moment. The release note and the guide say it
plainly and give the way out: `classifier.stability = "none"` for good, or
`KOTO_CLASSIFIER_STABILITY=none` or `KOTO_DECIDER=off` for one command.

**The level is the author's claim.** koto checks that a stable use can do what it
says, not that anyone has shown it works. A careless or hostile template can call
its uses stable. Such a template can already run any shell command as the user, so
this gives it no new way to reach the machine or the network. What it gains is the
user's key, for requests the template shapes, up to today's caps per command. The
advice stays the same: run only workflows you trust, and set `none` for one you
don't.

**What an answer can do is limited.** Text that a classifier reads may be written
to sway it. For questions, the ban on terminal states, confirmations and gates
holds for every stable use, as does the threshold, and an experimental answer
never acts. A stable check can be talked into passing. It then blocks nothing,
which is what happens with the classifier off, so a check shouldn't be the only
thing between a run and a step that can't be undone. The guide says that.

**A repository can only lower the setting.** `classifier.stability` in a
repository file can turn uses off or limit them to stable ones. The key and the
endpoint still can't come from there, and a key still goes only to an endpoint set
in the same place or to the default. An unrecognized value means `none`. Warnings
name the setting and where it was set, never the key. An unrecognized value isn't
repeated in the warning, since it may hold anything.

**An older koto must not ask.** A session can be continued by a version that
doesn't know levels, for a user whose old setting is `auto`. The compiled form
shows it an unasked use, so nothing is sent and nothing acts. Uses without a level
behave on those versions as they do today.

**Ending processes.** When a trial's time runs out, koto kills processes with
SIGKILL. It must hit only those the extraction command started. The list is read
again at the moment of the kill and holds only descendants of this koto process
that weren't there when the command started. koto starts nothing else while the
command runs. A process id could be reused between the reading and the kill. The
window is very short, and the kill can only reach processes the user may already
signal. On macOS a process that leaves its group survives, as it does today.

**A hanging trial can't hold a run.** A slow provider, a held lock or a command
that never ends costs at most the shared limit and the time to end the command.
The trial lock is created with mode 0600 in the session directory, like the
existing one.

**What the records reveal.** The new attribute holds one of two fixed words. The
agent's record now also has a declared answer or a fixed word for its absence. No
input, prompt or free text is added to an exported record.

**Remaining risk.** Two things are accepted rather than solved: a user who has
only set a key isn't told when a template first turns one of its uses stable, and
nobody but the author vouches for a level. A record of who promoted a use, and on
what evidence, is outside this change.

## Consequences

### Positive

- A user with a key and no setup gets proven answers only, and can tell what
  opting in to trials costs: about two seconds at most for a command.
- That trials change nothing follows from the structure. The engine gets the same
  gates on both settings, and the trial path can only return records.
- An author who says nothing can't steer anyone's run, and one who promotes a use
  is told at once if an answer in it couldn't act.
- A maintainer reads the classifier's answer and the agent's on one record.
- Two rules and two sets of modes become one rule.

### Negative

- With nothing stable, a user whose `auto` answers acted yesterday gets nothing
  asked after the upgrade.
- Today's `shadow` users stop recording until they choose again.
- A template that names a level doesn't compile on 0.59.1 or 0.62.1. A project that
  adds one has to raise the lowest koto version it supports first, and its users
  on older versions have to upgrade.
- An older koto that continues a session runs a levelled check's extraction command
  and asks nothing, so it spends that time for no result.
- A slow extraction command costs a trial user the full two seconds on every tick
  of that state, because an unasked criterion may be tried again.
- The compiled form says `off` for uses that aren't off, which can puzzle someone
  who reads it.
- When the agent leaves a state with `koto next --to`, the exported records don't
  say so. The question's record shows an answer with no decision beside it.

### Mitigations

- One line on standard error tells a user whose old setting now means off, and
  names the new setting. The guide and the release note cover the rest.
- The error that an older koto gives names the key it doesn't know, and the guide
  says to raise the minimum version before adding a level.
- The record of a trial that ran out of time says so, so an author can see that an
  extraction command is too slow and shorten it.
- A comment on the compiled fields, and the reference page, explain the `off`.
- The `--to` gap is left open. It would need a second new attribute, for which
  `koto.transition.directed` is a possible name.
