---
schema: design/v1
status: Planned
problem: |
  koto decides whether a classifier answer may steer a run by taking the lowest
  of the user's mode, the repository's mode and the mode an author wrote on each
  answer. No part of that says whether a use has been proven, the rule is applied
  in several places, and a check that is only being recorded still runs as a gate
  that can hold the state. A level per use needs one rule for what runs and acts,
  a place to run trials where they can't touch the run, and a compiled form that
  released versions of koto read safely.
decision: |
  Each use carries a level in the compiled template, stored where an older koto
  doesn't look. Old and new settings resolve to one value, and one function of
  that value and the level says whether a use isn't asked, is recorded, or acts.
  Stable uses keep today's path. Experimental ones run beside the gates, on a time
  account, a call budget and a lock file of their own, and write their records
  without handing anything back to the engine.
rationale: |
  Keeping trials out of the gates means a trial can't reach the run by
  construction, where today's recorded check would need an exception for every
  effect a gate has. Hiding levelled uses from older versions avoids a version
  check and lets those versions continue a session. A shared account is the only
  limit whose cost a user can state in advance.
upstream: docs/prds/PRD-usage-stability-levels.md
user_visible_surface: true
decision_provenance: inline-resolved
---

# DESIGN: Stability levels for classifier uses

## Status

Planned

## Context and Problem Statement

koto can hand two kinds of decision to a classifier, which its code calls the
decider. A routing question is an evidence field with a `decider` block: when a
state would stop for the agent, `consult_at_stop` in `src/engine/decider.rs` asks
the classifier first and may submit its answer as evidence. A check is a gate of
type `decider-check` whose criteria are graded by `CliCheckEvaluator` in
`src/cli/check_evaluator.rs`; a failed criterion can block the state, and a
criterion with no verdict holds the state until the agent answers it.

Whether an answer acts comes from `effective_mode`, the lowest of the user's mode,
the repository's mode and the mode the author wrote on that answer. Checks have
their own version, `effective_check_mode`. Nothing in either says whether the use
as a whole has been proven. The PRD asks for that: each use is `stable` or
`experimental`, a use that says nothing is experimental, and a user accepts stable
uses only (the default), both, or none. An experimental use must leave the run
exactly as it would have been, apart from up to two seconds of time and the
moment it takes to end a command.

Four things in today's code stand in the way.

- **A recorded check is still a gate.** A `shadow` criterion goes through the same
  evaluation as a `veto` one. It adds a gate result, an attempt number and a
  finding, it puts the state in `pending` when there's no verdict, and a `{{KEY}}`
  it can't resolve stops the run. None of that may happen for a trial.
- **Trials would share limits with proven uses.** One budget of four calls per
  `koto next` (`ConsultBudget`) and one `decider.lock` serve everything. A trial
  that spends the budget, or holds the lock during a slow call, would keep a
  stable use from being asked.
- **The waits add up.** A check waits up to 17 seconds for the lock, its
  extraction command may take 30, and each criterion may take two calls of two
  seconds. `run_shell_command` takes whole seconds, and after a kill it waits up
  to five more for the process group.
- **Released versions read our output.** A session's compiled template and log can
  be picked up by an older koto, whose user may have set `auto`. It must not ask,
  or act on, a use whose level it can't see.

The records have a gap too. The classifier's answer and the agent's decision are
exported as two records that a reader has to join, and a use that was never asked
leaves no trace.

## Decision Drivers

- **D1. A trial can't change a run.** (R18) This should follow from where trials
  run, not from a condition repeated at each place a gate result is used.
- **D2. One rule.** (R4, R11) What runs and what acts is computed by one function
  from the setting, the level and the answer's own mode.
- **D3. An upgrade never lets more through.** (R16, R31) No old setting and no
  template without a level may cause a request or an action that didn't happen
  before.
- **D4. Old versions stay safe.** (R28, R29) koto 0.12.2, 0.13.0, 0.59.1 and the latest
  release refuse or ignore a use that names a level. A session the new koto
  started can be continued by them without a request for such a use.
- **D5. Templates without a level compile to the same bytes and hash.** (R3) Every
  running session and every stored piece of evidence depends on that.
- **D6. One hard limit.** (R20) All trials in one `koto next` share 2,000 ms,
  which covers the lock wait, the extraction command, the calls and any retry.
- **D7. Stable uses are as they were.** (R19, R22) They keep today's waits, retry
  and handover to the agent, and never lose a call or a lock to a trial.
- **D8. Existing names stay, and new ones don't say "decider".** (R30) The one new
  exported attribute is `koto.classifier.stability`.
- **D9. A stable use can do what it says.** (R8) A stable use holding an answer
  that could never act is refused when the template compiles, with the reason.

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

- An older koto ignores fields of a compiled template that it doesn't know.
  Reading `FieldSchema` and `DeciderCheckSpec` in 0.59.1, 0.62.1 and 0.63.0 shows
  no rule against unknown fields.
- `koto next` in those versions loads a check whose `criteria` list is empty.
  Compiling and validating refuse one, but continuing a session does neither.
- Both come from reading. The plan tests them with the real binaries.

#### Chosen: Levelled uses go where an older koto doesn't look

A question that names a level is compiled into a new optional field of the
evidence field, `classifier`, and not into `decider`. It has the shape of the
`decider` block plus `stability`. Its answers have no mode, only `never: true`
where the author marked one. An older koto sees an ordinary evidence field, which
the agent fills in.

For a check, criteria that name a level go in a new optional list, `levelled`, on
`DeciderCheckSpec`. The existing `criteria` list keeps only those that name none.
An older koto grades the unnamed ones as it always did and never learns about the
rest. If none are left, it runs the extraction command, asks nothing and passes.

New code never reads the two places itself. An accessor on the field, and one on
the check, returns every use with its level, and says whether the author wrote the
level or left it out.

A template that names no level writes neither field, so its bytes and hash don't
change. The declaration hash that ties evidence to a use already leaves modes out.
It is computed from the same parts in both places and leaves the level out too, so
evidence gathered while a use is experimental still counts when somebody considers
making it stable.

The same step adds the compile errors for levels; the list is under Key
Interfaces.

#### Alternatives Considered

**Add only a `stability` field and keep the modes**: the smallest change to the
schema. Rejected because an older koto drops the field and sees `auto` or
`shadow`, so it asks and may act (D4).

**Keep the `decider` block and compile every answer as `off`**: an older koto
skips a state whose answers are all `off`, and it would still show the agent the
block's descriptions. Rejected because an experimental question may share a state
with an unnamed one. The older koto then sends every question on the state, the
`off` one included.

**Raise the compiled format's version so that older koto refuses it**: simple, and
nothing could be misread. Rejected because the whole session would then stop on
the older version, for a use that could have been skipped. The PRD asks that the
run goes on.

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

An unrecognized value counts as `none` in its place, with a warning. So does one
that is there but can't be read: the wrong type (`mode = false`), a `[decider]` or
`[classifier]` that isn't a table, or a variable that isn't Unicode. Today loading
drops those and they look unset. That was safe while unset meant off, and with
`stable` as the default it no longer is. An empty variable counts as unset. The 28
rows of the PRD's settings table are the tests for these steps.

One pure function, `use_policy(setting, level)`, then answers `NotAsked`, `Record`
or `Act`. It is the only place where the setting meets a level:

| Setting | Stable | Experimental, or no level |
|---|---|---|
| `none` | `NotAsked` | `NotAsked` |
| `stable` | `Act` | `NotAsked` |
| `experimental` | `Act` | `Record` |

A second small function, `answer_mode(policy, answer)`, gives the mode of one
answer. It takes the accessor's view of the answer, so it knows whether the use
names a level. Under `Act` the mode is `never` for an answer marked so and `auto`
otherwise. Under `Record` it is `never` for one marked so and `shadow` otherwise.
Under `NotAsked` it is `off` for every answer, and `consult_at_stop` returns
before it calls the port when all are `off`, as it does today. In a question
without a level, an answer declared `off` also stays `off`, so a question whose
author switched every answer off is still not asked. The existing evaluation,
threshold and routing code reads those modes as it does today, and
`koto.decider.mode` keeps its meaning. For a criterion, `Act` gives `veto` and
`Record` gives `shadow`.

`effective_mode`, `effective_check_mode` and `DeciderPolicy`'s pair of modes are
removed, so no second rule is left.

#### Alternatives Considered

**Translate levels into modes and keep the current rule**: a stable use becomes
`auto`, an experimental one `shadow`, and the setting becomes a mode. Rejected
because a mode can't express the default. `auto` for the user means both that
stable answers act and that `shadow` answers are asked, so experimental uses would
run on the `stable` setting.

**Remove uses that don't run from the template before the tick**: opted-out users
already get this for checks. It would leave the engine with no rule at all.
Rejected for questions, because `koto next` serves a field's and its values'
descriptions from the block (`src/cli/next_types.rs`), and an agent that has to
answer still needs them. It is kept for checks.

### Decision 3: Where a trial runs in a tick

Resolved inline.

A trial may add time and nothing else. A trial question is close to that today: a
consultation whose answers can't act leaves the state to stop as it would have. A
trial check isn't, because a check is a gate. Even one that passes creates an
attempt number, and the response reports attempts.

Key assumptions:

- No transition can read a decider check's output. The compiler refuses it today
  with `E-DECIDER-CHECK-ROUTE`, and that stays.

#### Chosen: Trial checks run beside the gates, not as gates

Before the tick, the template view the engine works from is filtered by the
setting. Each check keeps only the criteria whose policy is `Act`. A check left
with none, or that never had any, is dropped, command included, as every check is
today for a user who isn't opted in. So the engine sees the same gates on `stable`
and on `experimental`.

When a state's gates have been evaluated, and before the engine decides whether
they block, it calls a new method on the decider port, `trial_checks`. Calling it
there means a trial beside a failing gate is recorded too; otherwise the figures
would lean towards runs whose gates pass. The port grades the state's experimental
criteria and holds their `decider_checked` records until the next event that the
engine's loop or `koto next` itself appends (Decision 4). The method returns nothing, so there is no gate result, no finding,
no `gate_evaluated` event, no attempt and no handover to the agent. Under the
log's lock, just before the held records are written, koto checks that the visit
they belong to is still the current one, and drops them if another process has
ended it meanwhile. A question's late record is kept today, but an exported record
takes its visit from its place in the log, and a verdict filed under the wrong
visit would be compared with the wrong outcome. A line goes into the local ledger
only after its event is in the log. A check the user has overridden on this visit
is skipped, as it is today.

A check with both kinds of criteria runs its extraction command once. The stable
criteria are graded first, inside the gate, and the evaluator keeps the output for
the rest of that state so the trial criteria can use it.

Trial questions stay in `consult_at_stop`, with the port told which kind of
consultation this is. All questions on a state have the same policy, since the
compiler refuses a state that mixes stable with experimental or unnamed ones.

Four side effects are removed as well, because each could reach the response or
stop the run. A trial's extraction command isn't recorded with the tick's command
outcomes, which feed the hint about a missing program. A `{{KEY}}` its command
can't resolve, or whose value is refused, is recorded as `extraction_failed`. An
unreadable log is passed over. And a trial's record that can't be written is a
warning on standard error rather than a failed tick.

The structure covers what koto does. It can't cover what the author's command does
to the working directory, and on `stable` that command wouldn't have run. The
guide therefore says that an extraction command must only read, and must survive
being cut off.

#### Alternatives Considered

**Keep trial criteria in the gate and make them never block**: the smallest patch,
close to today's `shadow`. Rejected because each effect of a gate result would
need its own exception (attempts, `pending`, findings, refused substitutions), and
a new effect added later would leak by default (D1).

**Run trials after the response has been printed, in a separate process**: the run
would lose no time at all. Rejected because the state may have moved on, the
extraction command would read a changed working directory, and every `koto next`
would leave a process holding the user's key. It is the option to return to if two
seconds turns out to be too much.

### Decision 4: How the trials' time is limited

Resolved inline.

All trials in one `koto next` share a limit of 2,000 ms for everything they
wait for. When it runs out the run goes on, and an extraction command
still running is ended with the processes it started. Stable uses keep today's
waits and can't lose a call, the lock or time to a trial, even one in another
process.

Key assumptions:

- A call takes under 400 ms at the 95th percentile, as the authoring guide says.
  Four calls, today's cap, then leave about 400 ms for the lock and the command.

#### Chosen: A shared time account, with its own lock and call budget

A `TrialAccount` is created once per command and shared by the port and the check
evaluator. It holds the time left, a budget of four calls and the unit budget for
trials that grade units, both the same size as today's. On a state that also has
experimental questions, its checks leave the last 500 ms to them. A question that
wasn't asked isn't tried again on the visit, so without this one slow command
could keep it from ever being asked. Each piece of trial work opens a span on the
account, and closing it subtracts the time that passed. Work outside a span isn't
counted, so a stable use or an ordinary gate between two trials costs them
nothing.

Inside a span, every wait is given the time left:

| Step | Today, for every use | For a trial |
|---|---|---|
| Waiting for the lock | questions don't wait; checks up to 17 s at the default timeout, 60 s at most | up to the time left |
| Extraction command | the check's `timeout`, 30 s by default | the shorter of `timeout` and the time left less 200 ms |
| Ending the command | up to 5 s for its group, then no bound on reading its output | in the 200 ms kept for it: SIGTERM, SIGKILL after 50 ms, done by 100 ms; then 100 ms for the output |
| One call | `decider.timeout_ms`, 2 s by default | the shorter of `timeout_ms` and the time left |
| Retry | checks retry once, with a full timeout | once, only if time is left |
| Reading context keys | may fetch from cloud storage | this machine's copy only |
| Sending queued run records | before a command, a call or a wait | not done during trial work |
| Appending a record | no bound on the log's lock or on a cloud-backed session's batch lock; the first write of a tick also asks the bucket | no wait and no request of its own: the record goes in with the next event the engine's loop or `koto next` itself appends |

A command, a call or a retry isn't started with less than 50 ms left. The lock is
always tried once, since one try doesn't wait. An extraction command stops 200 ms
before the time is up, so that ending it normally fits into the limit too. One
`koto next` then waits for its trials for 2,000 ms at most. The 200 ms are an aim,
not a bound: a loaded machine can take longer to end a command. Local file
work comes on top, reading the log and writing one short line for each record. It is the same
for one trial or twenty, in one state or several.

An append can wait for the log's lock, a cloud-backed session's batch lock and
version lock, and the run journal's lock, and the first append of a tick sends
requests to the bucket. None of these has a bound that fits a trial. So a trial
appends nothing itself. Its events (the check records, a trial question's
`decider_consulted`, and the `context_read` events for the inputs it read) are
held in memory and go into the log together with the next event that the engine's
loop or `koto next` itself appends anyway, not with one a helper writes: under the same hold of the log's lock, just before that event, in
the same batch. Their lines in the run journal go in the same write as that
event's. The tick waits, asks the bucket and pushes exactly as it would have for
its own event. The log is never marked as owed to the bucket for a trial alone,
because `koto next` replaces its answer with an error when something is still owed
at the end.

Such an event follows in every tick that succeeds. If the run moves on, it is the
transition, so the trial's record stays in its visit. If the run stops for the
agent, it is the record that the directive was shown, which every such response
appends. The remaining case is a command that ends in an error or is interrupted
after a trial. The held records are then lost, and the next `koto next` may ask
again and send the same text again. An error that comes back every time, such as a
directive that reads a capture nobody set, repeats that on each run. Today only a
command that is killed loses such a record. This is an exception to R21, which
wants every trial that wasn't asked recorded: R20 and the rule that a trial can't
change the run come first. The same goes for a delivery record that can't be
appended, which is only a warning today.

A reader can't tell such a loss from a use that wasn't asked. The agent's decision
then stands without a classifier's answer, as it does when the setting or a
missing key left the use out. `koto decider report` counts it in no group: neither
as agreement or disagreement nor as not asked.

The held records belong to `handle_next`, not to the port, because the port is
gone before the delivery record is written. An exit hook prints one warning when a
command ends with records still held; a killed command can't.

The process keeps the trial lock until the held records are written, so another
process doesn't ask the same thing meanwhile. A later trial in the same command
uses the hold it already has and doesn't take the lock again, which would be
waiting for itself. Only trials wait for that lock, each within its own limit.

A state with many trials or a slow provider leaves some of them recorded as not
asked.

The lock is a new file, `classifier-trial.lock`. A stable use takes `decider.lock`
as it does today and never waits for a trial. A process may hold the trial lock
when it takes `decider.lock`, never the other way round, so two processes can't
block each other. An extraction command that a stable criterion needs runs under
the gate, keeps today's limits and isn't counted.

To end a command, koto needs to find processes that have left its group. On Linux
it makes itself a child subreaper while the command runs, as the background runner
already does, and notes its descendants by process id and start time before it
starts the command. When time runs out it signals the group and every descendant
that is neither on that list nor below a process on it. If the list wasn't empty
when the command started, an orphan that koto adopts could come from a process on
it, even from one that has exited since, so koto then leaves every orphan it
adopts alone, with everything below it. One exception: a process that koto has
already seen below the command stays a target, by process id and start time, even
after it becomes an orphan. SIGTERM goes out at once and SIGKILL from 50 ms on. It
reads the list again and repeats until nothing is left or 100 ms have passed. No
wait for a child blocks beyond that. Then it reaps what it adopted and restores
the subreaper setting. SIGTERM comes first so that a command can remove its own
lock files. On macOS koto can only signal the group, which is also today's limit
there and falls short of the PRD.

**What each setting costs.**

| Setting | Time the classifier adds to a `koto next` |
|---|---|
| `none`, or no key | none |
| `stable`, and the template marks no use stable | none: no call, no extraction command, no wait for a lock |
| `stable`, with a stable use | that use's own waits, the ones an `auto` answer or a `veto` criterion has today; the 2,000 ms limit isn't for them |
| `experimental` | the same as `stable`, plus at most 2,000 ms for all trials together; ending a command normally fits into that, and a loaded machine can take longer |

The second row follows from two places. `for_setting` drops every criterion that
can't act, unnamed ones included, and then every check with none left, before a
gate runs. So there is no evaluator to run a command or take a lock, and
`trial_checks` has nothing set aside for it. A question whose answers are all
`off` is passed over in `consult_at_stop` before the port, which takes the lock
and sends the request. What remains is reading the configuration and building a
client that opens no connection. The test
`stable_setting_with_no_stable_use_waits_for_nothing` shows it on a workflow with
an experimental and an unnamed question and a check of each kind. The stand-in
counts no request, the extraction command's marker file isn't there, and `koto
next` goes on while another process holds both locks.

#### Alternatives Considered

**A bounded append of its own for a trial's record**: it would be in the log at
once. Rejected because it needs a bound on four locks, and in a cloud-backed
session the first write of a tick still sends requests that can take a minute.

**A shorter limit per use**: easy to explain, with no shared state. Rejected
because the delay grows with the number of trials, so nobody can say what opting
in costs (D6).

**One deadline, set when the first trial starts**: simpler than counting spans.
Rejected because stable work and ordinary gates between two trials would use up
the trials' time, and more of them would go unasked for no gain to the run.

**One lock, with trials giving way to stable uses**: keeps a single file. Rejected
because a call in flight can't give way. A stable check would wait for it, and a
stable question, which doesn't wait, would go unasked (D7).

**Run trials in parallel within the limit**: more would fit. Rejected for now
because the provider client, the budgets and the evaluator are all
single-threaded, and today's cap already fits one after another.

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
`decider_fallback`, gain an optional `stability`. An event leaves it out for a use
without a level, so it reads like one written before this change. Every exported
record about a use carries the level as `koto.classifier.stability`, which is
`experimental` for a use without one, including `decider_field`, `decider_answered` and
`decider_check_answered`.

`decider_answered`, the record of the agent's decision, gains
`koto.decider.answer`: the value the consultation's own record has, computed by
the same `ledger_column` function. It is a declared value, `below_threshold`,
`escape` or `no_answer`. On `decider_check_answered` the same attribute already
holds the agent's answer, so the reference page says for each record whose answer
it is.

A use that wasn't asked is recorded with a new value of an existing attribute:

- A criterion's `decider_checked` has the outcome `unanswered` and the reason
  `not_asked_in_time`, or `cap_spent` (`unit_limit` for units) when the calls ran
  out. Those last two reasons exist.
- A question's `decider_consulted` has the new outcome `not_asked`, with the
  reason `not_asked_in_time` or `cap_spent`. `koto.decider.answer` is then
  `not_asked` on it and on the agent's record, which carries the reason too.

A trial that waited for the lock until time ran out is `not_asked_in_time`, and so
is one whose extraction command used the time up. One that was asked and timed out
has the existing outcome `error` and the answer `no_answer`, or the reason
`provider_error`.

The log is read before any of these is written, so a use that already has a real
result for the visit doesn't get a second record saying it wasn't asked. When both
exist, because two processes ran at once, the real one counts.
`prior_consultation` and the export's pairing code take the visit's first
consultation today. Both change to the first one that isn't `not_asked` and, when
there is none, the first `not_asked`. So a question recorded as not asked still
counts as consulted on that visit, and the agent's record can say why there is no
answer.

A question recorded as not asked isn't asked again on that visit. A criterion may
be, by a later `koto next`, and the later record stands. A trial criterion that
was asked and got no verdict isn't asked again for the same input on that visit,
so a provider that is down doesn't cost a call on every tick. An outcome
that sent nothing (over budget, a failed extraction, an empty slice, `busy`, or no
calls left) is recorded once on a visit for each criterion, unit, input and
reason, so a state that waits for many ticks doesn't record it on each.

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

Each use carries a level in the compiled template, stored where an older koto
doesn't look. The settings, old and new, resolve to one value before anything else
runs, and one function of that value and the level says whether a use isn't asked,
is recorded, or acts. A stable use then follows today's path, with today's waits,
retry and handover to the agent. The confidence threshold and the ban on routing
to a terminal state, a transition that needs confirmation or one that depends on a
gate hold for it as they do for an `auto` answer now, both when the template
compiles and when it runs.

An experimental use takes a separate path. Experimental criteria are taken out of
the gates the engine sees and graded beside them, through a method that returns
nothing to the engine. Experimental questions are asked at the same point as today
and their answers can't act. All of it draws on one account per command: 2,000 ms,
four calls, and a lock file of its own. When the account is empty the remaining
trials are recorded as not asked and the run goes on.

Every record about a use carries its level. The record of the agent's decision
also carries what the classifier said, so a maintainer reads one line instead of
joining two. A trial check has no agent's decision to sit beside: its record names
the visit, and a reader compares the verdict with what happened next there. That
is weaker evidence, and the documentation says so.

The pieces support each other. Because older versions don't see a levelled use,
there's no version check anywhere. Because the gates are the same on `stable` and
`experimental`, nothing koto does for a trial can reach the run. And because
trials have their own lock and budget, a proven use behaves the same whether or
not the user helps with trials.

What this costs: a trial check's verdict isn't compared with an agent's, some
trials go unasked on slow days, and `experimental` adds up to 2,000 ms to a
command that reaches a trial, or somewhat more when a loaded machine is slow to end
an extraction command. On the day it ships no use is stable, so the default
setting asks nothing.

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
  `FieldSchema.classifier`, and the accessor that gives a field's question from
  either place with its level, its descriptions and its answers.
- `src/template/decider_check.rs`: `DeciderCheckSpec.levelled`, and one iterator
  over all criteria with their levels. `validate_spec`, the duplicate check, the
  share each criterion gets of the unit budget and the limit of criteria per state
  all use it.
- `src/decider/stability.rs` (new): `ClassifierSetting`, `UsePolicy`, `use_policy`
  and `answer_mode`.
- `src/decider/record.rs`, `src/decider/check.rs`: the optional `stability`, the
  outcome `not_asked`, and the reasons `not_asked_in_time` (both kinds) and
  `cap_spent` (new for questions).

**Compiler**

- `src/template/compile.rs`: `SourceDecider` and the criterion parser accept
  `stability`; `lower_decider` and `compile_decider_check` write the compiled
  form.
- `src/template/types.rs`: the new checks, in `validate_deciders`.

**Settings**

- `src/config/mod.rs`, `src/config/validate.rs`, `src/config/resolve.rs`: the key
  `classifier.stability` in user and repository files (and in
  `PROJECT_ALLOWLIST`), `KOTO_CLASSIFIER_STABILITY`, and the steps of Decision 2.
  `DeciderSettings::opted_in` is true when the setting isn't `none` and the key
  and endpoint pass today's rules. `koto config get` and `list` print the resolved
  setting.
- `scripts/run-evals.sh` and the scripts that clear the old variables clear the
  new one too.

**Running uses**

- `src/cli/check_evaluator.rs`: `without_checks` becomes `for_setting(template,
  setting)`, which keeps the acting criteria and returns the experimental ones by
  state. The evaluator gains the grading of trial criteria. `CliDeciderPort` holds
  a shared reference to it.
- `src/cli/decider_answer.rs`: `koto decider answer` finds a criterion in either
  list. Without this the agent couldn't answer for a stable one. An experimental
  criterion is refused as today, because none was handed to the agent.
- `src/cli/next_types.rs`: descriptions come from the accessor.
- `src/cli/trial.rs` (new): `TrialAccount` and its spans, the trial lock, and the
  held records.
- `src/cli/mod.rs`: `handle_next` owns the account and the held records and shares
  them with the port, the evaluator and the appends that take them along (see
  `append_event_with` below), and registers
  the exit hook for the warning. A hook has to be `Send + 'static`, so it reads a
  shared flag that says whether records are held, not the records.
- `src/cli/decider_port.rs`: a trial consultation waits for the trial lock, reads
  context from the local copy and uses the account.
- `src/engine/decider.rs`: the mode of each answer comes from `use_policy`; the
  port keeps the trials' counter; `DeciderPort` gains `trial_checks` and
  `ConsultReply` gains `NotAsked`; `prior_consultation` prefers a real
  consultation to a `not_asked` one. The engine hands a trial question's events to
  the port, which holds them.
- `src/engine/advance.rs`: calls `trial_checks` once per state per command, before
  the blocking decision, also in a state whose gates were all filtered out.
- `src/action.rs`: `run_shell_command_within`, described below.
- `src/decider/jev.rs` and the `Decider` trait: `decide_within(request, limit)`.
  The default method calls `decide`, so stand-ins keep working.
- `src/session/context.rs`: `get_local`, which on a cloud-backed store reads only
  this machine's copy, as `read_events_local` does for the log.
- `src/session/mod.rs`, `src/session/local.rs` and `src/session/cloud.rs`:
  `append_event_with(held, event)`, today's append of `event` with the held trial
  events written before it under the same locks. If they can't be written, no part
  of a line is left behind and `event` still is written. While records are
  held, the appends of the engine's loop go through it, and so do those `koto next`
  makes itself after the loop. Helpers that append on their own (a pool wait that
  is released or settled, a finished batch) don't, and neither does `koto next --to`.

**Records**

- `src/telemetry/mod.rs`: one journal write for several events, the level on the
  six record kinds, and the classifier's answer on `decider_answered`.
  `src/telemetry/pairing.rs` follows the same rule as `prior_consultation`.
- `src/decider/report.rs`: `ledger_column` gains `not_asked`, which the report
  leaves out of its paired counts. An answer to an experimental or unnamed question
  without an agent's decision on its visit, one left with `koto next --to` included,
  goes into a group "no decision recorded" and no longer into the list of
  disagreements. The rule that such an exit keeps a value from being proposed stays,
  as a condition of its own. An answer that acted, in an old record without a level,
  isn't in the group. A trial that got no answer isn't in the group either, and isn't
  listed as a disagreement. Criteria keep their own table (`tally_checks`). The fixture
  report reads `never` through the accessor. Its advice says "make the use stable"
  and that a maintainer decides.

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

A criterion takes the same key beside its `rule_id`. With a level, an answer's
mode may only be `never`, and a criterion may not have a `mode`.

**Compiled form** of that field, which has no `decider` key:

```json
{"field_type": "enum", "values": ["proceed", "stop"],
 "classifier": {"stability": "stable",
                "answers": {"proceed": {"description": "The change is ready", "threshold": 0.9},
                            "stop": {"description": "The change isn't ready", "threshold": 0.9, "never": true}}}}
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
| `E-CLASSIFIER-NEVER-ACTS` | in a stable question, an answer not marked `never` that no conditional transition accepts or whose every accepting transition breaks a rule of `E-DECIDER-FLOOR`, or every answer marked `never` | yes |

A transition whose `when` doesn't name the field counts as accepting any answer,
because it may match on other evidence. One that names it accepts an answer by
type, as the engine does: `"true"` doesn't accept the boolean `true`. Three cases
can still only be caught when the workflow runs, as today: an answer that turns out to match a transition that
breaks one of those rules without naming the field, such as one that reaches it
as `evidence.<field>`, while another transition was open to it; an answer that
matches several transitions; and an answer that then matches none, because a
transition's other conditions don't hold. The answer then doesn't act and the agent decides.

**Running a command within a limit**

```rust
/// Run `command` for at most `limit`. When the limit passes, end its process
/// group and, on Linux, every process started for it since, with SIGTERM and, 50 ms
/// later, SIGKILL. It aims to return within 200 ms of the limit; a loaded machine
/// can take longer.
pub fn run_shell_command_within(
    command: &str, working_dir: &Path, limit: Duration, env: &CommandEnv,
) -> CommandOutput
```

It doesn't call `telemetry::flush`. A command that exits but leaves a process
holding its output open is treated as one that ran out of time.

**Grading trial checks from the engine**

```rust
/// Grade the experimental criteria of `state` and hold the records.
/// `question_follows` says that the state has a question on trial, for which
/// 500 ms are kept. The default does nothing.
fn trial_checks(&mut self, state: &str, question_follows: bool) {}

/// Hold the records of a trial question, in order, and the visit's lock for
/// the next event `koto next` itself appends.
fn hold_trial(&mut self, records: Vec<HeldRecord>, guard: VisitGuard) {}

/// A question's reply when time or calls ran out: recorded, never routed.
ConsultReply::NotAsked(Box<DeciderConsultation>)
```

The consultation in `NotAsked` is complete: the provider's name and the endpoint's
origin come from the settings and the directive's size is computed as for any
consultation, while the model is `unknown` and the latency 0.

The port is given the criteria that `for_setting` set aside. It substitutes the
command and takes the declaration hashes as the gate closure does today, and reads
overrides from the log.

**The warning.** With `none` in effect and a key set, `koto next` prints one line,
once, if the command was in a state that holds a use:

```
warning: decider.mode = "shadow" in user config now turns the classifier off, so its key isn't used; set classifier.stability to stable or experimental to turn it on
```

When a new value gave the `none`, the line names its place instead. It prints a
value only when it is one of the known words.

**Exported records.** A question the classifier wasn't allowed to decide, on the
agent's record:

```json
{"kind":"decider_answered","koto.seq":14,"koto.visit.seq":9,"koto.state":"review","koto.decider.field":"verdict","koto.decider.agent_answer":"stop","koto.decider.answer":"proceed","koto.classifier.stability":"experimental","koto.decider.consulted_seq":12}
```

An experimental criterion's record, and what came next on the same visit (common
fields left out). A reader matches them on `koto.session.id` and `koto.visit.seq`:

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
   uses the output the stable criteria already produced or runs the command, waits
   for the trial lock and reads the log. It grades each experimental criterion
   that has no verdict and no failed attempt for this input on this visit. One
   recorded only as not asked is tried again. The port holds the records.
4. If the state would stop for the agent and declares a question,
   `consult_at_stop` asks. For a stable question that is today's path. For an
   experimental one the port opens a span, waits for the trial lock unless this
   command holds it, the result is held by the port, and the engine stops as it
   would have. Held records go into the log with the next event that the engine's
   loop or `koto next` itself appends. After a question that is always one after
   the loop; a check's records can go with the transition. An event that a helper writes
   earlier in the same tick, a finished batch for example, doesn't take them
   along: the record then stands after that event, with its own, earlier time.
5. A trial that finds the account empty reads the log and, if the visit has no
   real result for it, is recorded as not asked, without taking the lock.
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

- `Stability`, `FieldSchema.classifier`, `DeciderCheckSpec.levelled` and the two
  accessors in `koto-session-reader`, and every reader of a use moved to them,
  `koto decider answer` included
- the parser and validation changes, with a test for each refusal
- a test that every existing fixture compiles to the same bytes and hash

### Phase 2: The setting and the rule

Depends on phase 1. It starts with a test that fails on today's code: with an old
`shadow` and a key, nothing is asked and nothing acts. Deliverables:

- `ClassifierSetting`, `use_policy`, `answer_mode`, and the removal of the two
  older rules
- `for_setting`, which at this point only drops the experimental criteria
- resolution, configuration commands and the warning, with one test for each row
  of the PRD's settings table
- existing tests that relied on `auto` or `veto` without a level now name
  `stability: stable`

### Phase 3: The trial path

Depends on phase 2. Deliverables:

- `TrialAccount`, the trial lock, `run_shell_command_within`, `decide_within`,
  `get_local` and `append_event_with`
- `trial_checks`, and trial consultations in the port
- the outcome `not_asked` and the new reasons, with a test that a question
  recorded as not asked isn't asked again on the visit, and one for a real
  consultation beside it
- tests that compare the visited states and responses on both settings, for a slow
  provider, a held trial lock, a slow command and all three together
- a test that a trial's records are in the log directly before the event they go
  with; one that a tick in a cloud-backed session sends the bucket the same
  number of requests on both settings; and one that a tick that ends in an error
  loses them with a warning and gives the same error as on `stable`
- a test with an experimental check and an experimental question in one state,
  where both are asked
- a test that no process and no lock is left behind, and that a server started by
  a script that began before `koto next` and ended during the trial is left alone
  with its child process, while a child of the extraction command that ignores
  SIGTERM is ended
- the test for the zero case, named in Decision 4

### Phase 4: Records and the report

Depends on phase 3. Deliverables:

- `koto.classifier.stability` on six record kinds, `koto.decider.answer` on
  `decider_answered`, and the updated allow-lists and golden journal
- the report's `not_asked` column, its group "no decision recorded" and its wording

### Phase 5: Documentation, skills and evals

Depends on phases 1 to 4. Deliverables:

- `docs/guides/decider-authoring.md` and `docs/guides/cli-usage.md`
- `docs/reference/` pages `error-codes.md`, `run-journal.md`, `signal-contract.md`
  and `session-feed.md`, and `docs/workspace-layout.md`
- the koto-author, koto-user and koto-adhoc skills; koto-author evals 9 and 10
  rewritten, koto-user evals 15 and 17 reworded, and one new eval
- the changelog entry, which is also the release-note text. Both it and the guide
  say that koto ships with no use marked stable, so on the default setting nothing
  is asked until a template marks one, while the `experimental` setting does ask.
  They also say what a key alone then sends, what changes for someone with an old
  setting and how to get trials back, how to turn everything off for good and for
  one command, and why the setting says "classifier" while the block is `decider:`
- in the guide, next to the rule that an extraction command must only read, one
  sentence that it should take its text from the declared inputs or from files and
  not call koto
- in the guide, next to the advice to raise the minimum version: "A stable check
  passes without asking on an older koto that continues a session a newer one
  started, as it does when the setting is `none`."
- in the guide, on what a check is worth when the classifier is off: "With the
  setting at `none`, or without a key, koto leaves a check out and doesn't run its
  command. An older koto that continues a newer session may run the command of a
  check that names a level, but it doesn't look at the result, not even when the
  command fails. In all these cases the run goes on, and that proves nothing about
  what the check asks. If a check must hold, don't rely on the classifier alone:
  add a command gate, or have a person confirm."

### Phase 6: Older versions and the sample run

Depends on phases 1 to 4. Deliverables, with their output shown in the pull
request:

- real binaries of 0.12.2, 0.13.0, 0.59.1 and the latest release (0.63.0 or later) given
  templates with a level, with a key and `KOTO_DECIDER=auto`, against a stand-in
  that counts requests
- 0.59.1 and the latest release continuing a session that waits at a stable check, with a
  command that succeeds and one that fails, to show that it passes without asking
- 0.59.1 and the latest release continuing a session the new koto started, with
  the old setting at `shadow` and then `auto`, including a state with an
  experimental and an unnamed question, where the request's body is checked
- a sample workflow with a stable question, an experimental question and a check
  without a level, run at each setting

## Security Considerations

The change alters when workflow text leaves the user's machine and when an answer
from outside steers a run. It adds no dependency, no new kind of data and no new
place to send it.

**A key alone now turns stable uses on.** Until now a key did nothing without a
mode. After this change a user with a key, and no other setting, sends the
declared inputs of stable uses to the provider and lets the answers act. No
template has a stable use on the day this ships, so the first request comes with a
later template update, not with the upgrade. That delay is a risk of its own,
because the user isn't told at that moment. The release note and the guide say it
plainly and give the way out: `classifier.stability = "none"` for good, or
`KOTO_CLASSIFIER_STABILITY=none` or `KOTO_DECIDER=off` for one command.

**The level is the author's claim.** koto checks that a stable use can do what it
says, not that anyone has shown it works. A careless or hostile template can call
its uses stable. Such a template can already run any shell command as the user, so
this gives it no new way to reach the machine or the network. What it gains is the
user's key. It chooses the questions and the inputs, so any text its commands or
context keys hold can go to the provider under the user's account, up to today's
caps per command. The advice stays the same: run only workflows you trust, and set
`none` for one you don't.

**What an answer can do is limited.** Text that a classifier reads may be written
to sway it. For questions, the ban on terminal states, confirmations and gates
holds for every stable use, as does the threshold, and an experimental answer
never acts. A stable check can be talked into passing. It then blocks nothing,
which is what happens with the classifier off, so a check shouldn't be the only
thing between a run and a step that can't be undone. The guide says that.

**A repository can only lower the setting.** `classifier.stability` in a
repository file can turn uses off or limit them to stable ones. The key and the
endpoint still can't come from there, and a key still goes only to an endpoint set
in the same place or to the default. An unrecognized or unreadable value means
`none`. Warnings name the setting and where it was set, never the key. An
unrecognized value isn't repeated in the warning, since it may hold anything.

**A repository's file counts only once the user trusts it.** koto ignores a
project file the user hasn't trusted, and any change to a trusted one needs trust
again. That stays. So a fresh clone that says `none` runs at the user's setting,
and adding the new key to a trusted file lifts the old cap too until each
contributor trusts it again. Before this change an ignored file left the
classifier off for a user who had only a key; now it leaves it at `stable`. The
guide and the release note say so, and that a repository whose text must not be
sent can't rely on this file.

**An older koto must not ask.** A session can be continued by a version that
doesn't know levels, for a user whose old setting is `auto`. The compiled form
keeps such uses where that version doesn't look, so nothing is sent and nothing
acts. A stable check then passes without a word, whatever its command did, as a
check does under `none`. A project that depends on one has to raise its minimum
version, and a check that must hold can't rely on the classifier alone. The older
version doesn't know the new setting either: `KOTO_DECIDER=off` works on every
version, but `classifier.stability = "none"` doesn't stop unnamed uses there.
Someone who runs both also sets `decider.mode` to `off`. Uses without a level
behave on those versions as they do today.

**Ending processes.** When a trial's time runs out, koto ends processes with
SIGTERM and then SIGKILL. It must hit only those the extraction command started,
so it leaves out every process that was there before and everything below one, and
an orphan that may have come from one. Such an orphan can outlive the limit. The
one exception is a process of an earlier command that koto cut off and that hasn't
disappeared yet: koto remembers it by process id and start time and ends it too. A
process id could be reused between the reading and the signal; the start time is
compared to make that unlikely, and koto can only reach processes the user may
already signal. On macOS a process that leaves its group survives, as it does
today.

**A cut-off command.** For a trial the cut comes at 1.8 seconds or less rather
than at 30, so it will happen often for a slow command. One that writes to the
working directory can leave half its work there. SIGTERM first lets a tool such as
git remove its lock file. The guide says that these commands must only read.

**A hanging trial can't hold a run.** A slow provider, a held lock or a command
that never ends costs at most the shared limit. Ending the command normally fits
into it; a loaded machine can take longer.
A trial makes no bucket request and waits for no other writer's lock but another
trial's, because its records go in with an event the tick writes anyway. If the
command ends in an error first, they are lost, and the text may be sent again on
every run that ends the same way. The trial lock is created with mode 0600 in the
session directory, like the existing one.

**What the records reveal.** The new attribute holds one of two fixed words. The
agent's record now also has a declared answer or a fixed word for its absence. No
input, prompt or free text is added to an exported record.

**Remaining risk.** Four things are accepted rather than solved. A user who has
only set a key isn't told when a template first turns one of its uses stable; that
should be weighed again before the first use is made stable. Nobody but the author
vouches for a level. A repository's limit waits for the user's trust. And a stable
check doesn't block on an older koto. A record of who promoted a use, and on what
evidence, is outside this change.

## Consequences

### Positive

- A user with a key and no setup gets proven answers only, and can tell what
  opting in to trials costs: 2,000 ms at most for a command, somewhat more when a
  loaded machine is slow to end an extraction command, and nothing on the
  default setting while no use is stable.
- That koto does nothing with a trial's answer follows from the structure. The
  engine gets the same gates on both settings, and the trial path has nothing to
  hand back to it.
- An author who says nothing can't steer anyone's run, and one who promotes a use
  is told at once if an answer in it couldn't act.
- A maintainer reads the classifier's answer and the agent's on one record.
- Two rules and two sets of modes become one rule.

### Negative

- With nothing stable, a user whose `auto` answers acted yesterday gets nothing
  asked after the upgrade.
- Today's `shadow` users stop recording until they choose again.
- A template that names a level doesn't compile on 0.59.1 or 0.62.1. A project
  that adds one has to raise the lowest koto version it supports first, and its
  users on older versions have to upgrade.
- An older koto that continues a session still runs the extraction command of a
  levelled check and waits for the lock, then asks nothing. It doesn't show the
  agent the descriptions written in a levelled question.
- A trial check's command runs on every tick of its state, even when every
  criterion has a verdict, because koto has to see the output to know that it
  hasn't changed. A slow one costs up to the full limit each time.
- An extraction command that takes more than about 1.8 seconds can't be tried this
  way, or more than about 1.3 in a state that also has a question on trial. A check
  that grades many units records about the first five. The figures lean towards
  small and fast checks.
- A command that ends in an error after a trial loses the trial's record, also one
  that says the use wasn't asked.
- When another process submits the agent's evidence while a record is held, the
  agent's record lacks the classifier's answer. That can happen today during the
  call; now the window lasts until the response is built.
- A trial reads only what this machine has, so a context key that is only in the
  bucket is recorded as `unset`. The guide says so.
- The compiled template keeps levelled and unnamed uses in two places.
- When the agent leaves a state with `koto next --to`, the exported records don't
  say so. The question's record shows an answer with no decision beside it.

### Mitigations

- One line on standard error tells a user whose old setting now means off, and
  names the new setting. The guide and the release note cover the rest.
- The error that an older koto gives names the key it doesn't know, and the guide
  says to raise the minimum version before adding a level.
- The record of a trial that ran out of time says so, so an author can see that an
  extraction command is too slow and shorten it. The guide gives about a second as
  the most it should take, and the bias in unit figures.
- One accessor reads both places, and nothing else does.
- The `--to` gap is left open in this change.
