---
schema: prd/v1
status: Draft
problem: |
  koto lets a workflow hand a routing question or a pass-or-fail check to a
  classifier, and gives the user one switch for all of them. Nothing says which
  uses have been proven, so an unproven answer can steer a run, and the proven
  ones can't be kept without letting the rest in.
goals: |
  Every classifier use is either stable or experimental, and a user accepts
  stable uses only, both, or none. Only a stable use can change a run. An
  experimental one leaves a record of the classifier's answer that can be
  compared with what the agent did, and an upgrade lets nothing new through.
upstream: docs/briefs/BRIEF-usage-stability-levels.md
---

# PRD: Stability levels for classifier uses

## Status

Draft

## Problem Statement

A koto workflow can let a classifier answer a routing question the agent would
otherwise answer, or grade a check the workflow declares. koto's existing names
call the classifier the "decider". Some of these uses have been measured against
what agents decided; others are new. The user can't tell which is which, and has
one switch for all of them in every workflow.

Set the switch so answers count and an unproven question can send a run down the
wrong path. Set it to record only and the proven questions save nothing, though
the user still pays for each call. Template authors can only say how much an
answer counts one answer at a time, so there's no way to say that a whole
question is still a trial.

Two more gaps make trials hard to run. The classifier's answer and the agent's
decision leave a run in separate exported records, so a reader has to match them
up. And a check that is only being recorded today still stops the run and waits
for the agent when the classifier gives no verdict.

## Goals

- A user who supplies a key and changes nothing else gets proven answers and no
  others.
- A user who opts in to trials helps prove new uses, and their runs take the
  same path they'd have taken without the trials.
- A maintainer can read, from a run's exported records, how a trial's answers
  compare with what the agent decided.
- After an upgrade the classifier never does more than it did the day before on
  the strength of an old setting or an old template.
- A person decides, use by use, when a trial becomes stable. Nothing in koto
  does it.

## User Stories

- As a developer with a classifier key and no other setup, I want proven answers
  to save my agent work and trials to stay out of my run, so that I don't have
  to know which uses are trials.
- As a workflow maintainer, I want my own runs to record what the classifier
  would have said next to what the agent decided, so that I can judge a new use
  without risking a run.
- As a template author, I want a use I say nothing about to count as a trial, so
  that I can't steer other people's runs by accident.
- As an existing user, I want my old setting to keep holding back at least what
  it held back before, and to be told when it now means off, so that an upgrade
  holds no surprise.
- As a repository owner, I want to limit which uses run in my repository, so
  that contributors don't send its text for trials.
- As a user who wants no classifier, I want one setting that turns it off, for
  good or for one command, so that nothing is sent.

## Requirements

"Use" means one routing question (an evidence field with a `decider` block) or
one criterion of a `decider-check`. "Acts" means the answer routes the run, or
the verdict passes, fails or holds a check.

### Functional

**The level**

- **R1.** A use can name its level with the key `stability`, whose value is
  `stable` or `experimental`. The key sits inside the `decider` block of an
  evidence field, and on each criterion of a `decider-check`. Any other value is
  a compile error naming the two allowed ones.
- **R2.** A use that names no level is experimental.
- **R3.** A template that names no level compiles as it does today, to the same
  template hash. Its declared answer modes are still accepted and don't make
  anything act.
- **R4.** The level alone decides whether a use can act. In a stable use every
  answer can act except one marked `never`. In an experimental use none can. A
  stable criterion behaves as a `veto` criterion does today, for a user whose
  answers count.
- **R5.** An answer marked `never` doesn't act on any setting, in a stable use
  too.
- **R6.** A use that names a level, either one, and also gives an answer the mode
  `off`, `shadow` or `auto`, is a compile error that says what to write instead.
  So is a criterion that names both a level and a `mode`.
- **R7.** The existing safety rules hold for a stable use as they hold for an
  `auto` answer today: the confidence threshold, and the ban on routing to a
  terminal state, a transition needing confirmation, or one that depends on a
  gate. They hold when the template compiles and again when it runs. The compile
  error's advice fits a use that names a level.
- **R8.** All routing questions on one state have the same level. A state that
  mixes stable with experimental or unnamed is a compile error. Criteria of one
  check may differ.

**The setting**

- **R9.** The user setting is `classifier.stability` in koto's configuration and
  `KOTO_CLASSIFIER_STABILITY` in the environment, with the values `stable`,
  `experimental` and `none`. Unset everywhere, it is `stable`.
- **R10.** What runs follows this table. Running a use also needs a key and an
  endpoint that pass today's rules, which don't change.

  | Setting | Stable use | Experimental use |
  |---|---|---|
  | `stable` | asked, and its answer acts | not asked |
  | `experimental` | asked, and its answer acts | asked, recorded, never acts |
  | `none` | not asked | not asked |

- **R11.** A repository's configuration can lower the setting (`none` is lowest,
  then `stable`, then `experimental`) and can't raise it. It still can't supply a
  key, an endpoint or a time limit.
- **R12.** An unrecognized value of the new setting counts as `none` where it was
  set, with a warning that names the place and the allowed values. An empty
  environment variable counts as unset.
- **R13.** `koto config set`, `unset`, `get` and `list` handle
  `classifier.stability` in user and repository configuration. `get` prints the
  setting in effect after every place has been counted, `stable` when nothing
  sets it.

**Old settings**

- **R14.** `decider.mode` and `KOTO_DECIDER` keep working with these meanings:
  `off` and `shadow` mean `none`, and `auto` means `stable`. In a repository's
  configuration `off` and `shadow` cap the result at `none` and `auto` caps
  nothing.
- **R15.** An old setting never lets more through than it did before. When old
  and new settings meet:
  - A new setting wins over an old one in the same place or a lower one. The
    environment is above the user's file.
  - An old setting in a higher place can only lower a new one below it.
  - `KOTO_DECIDER=off` always gives `none`, even beside a new setting in the
    environment, because it's documented as the way to turn the classifier off
    for one command.
  - A repository's value, old or new, is then a cap on the result.
- **R16.** When the result is `none` and a classifier key is set, koto prints one
  line saying the key isn't being used. If an old setting produced the `none`,
  the same line says so and names the new setting. The line is printed at most
  once per command, and only by a command that reaches a state holding a use.
  No other combination of valid values adds a warning.

**What an experimental use may do to a run**

- **R17.** With an experimental use asked, the run takes the same path, and the
  agent gets the same response, as if the use hadn't been asked. The one
  difference is time.
- **R18.** An experimental criterion that gets no verdict, for any reason, is
  recorded as having no answer and is passed over. It never holds the state and
  never asks the agent for an answer. A stable criterion keeps today's handover
  to the agent.
- **R19.** Asking an experimental use never delays a run beyond the time limit of
  each call. It makes one attempt, doesn't wait for another koto process to
  finish with the classifier, and after one call has failed no further
  experimental call is made by that command.
- **R20.** Experimental uses never take away from stable ones. The limits on how
  many calls one command makes are counted separately, so a stable use is asked
  exactly when it would be on the `stable` setting.

**The records**

- **R21.** For a question whose answer didn't act, the exported record of the
  agent's decision also holds the classifier's answer, in the existing attribute
  `koto.decider.answer` with its existing meaning. When the classifier gave none
  it holds `no_answer`.
- **R22.** Every exported record of a classifier consultation, and every record
  of what followed it, carries the level the use had, in a new attribute
  `koto.classifier.stability`. A use that names no level is recorded as
  `experimental`.
- **R23.** For an experimental criterion, the exported record holds the
  classifier's verdict, or that there was none and why, with what identifies the
  visit it was made on. koto records no agent answer for it, because none was
  asked. The documentation says the verdict is compared with what happened next
  in the run, not with an agent's decision, and that this is weaker evidence.
- **R24.** Existing attributes and stored records keep their names and meanings,
  and records written before this change can still be read.
- **R25.** `koto decider report` still reads the evidence of every use. Its
  fixture run works on the `stable` and `experimental` settings, needs a key as
  today, and is refused on `none`. Its advice speaks of making a use stable as a
  maintainer's decision, not of changing a mode.

**Compatibility**

- **R26.** No koto released before this change sends a question or a check from a
  template that names a level.
- **R27.** A session started by the new koto and continued by an older one asks
  nothing under the new setting alone. An older koto asks and acts only as its
  own old settings say.

### Non-functional

- **R28.** No new command, setting, field, error, exported attribute or file name
  contains the word "decider". Names that exist stay as they are.
- **R29.** The change makes no use stable. No template or fixture shipped to
  users names `stability: stable`, apart from documentation examples and tests.
- **R30.** The guides, the reference pages, the three koto-skills and their evals
  describe the levels and the setting, and no page still says that a mode decides
  whether an answer acts. The changelog tells an existing user what changes, how
  to get trials back, what a key alone now does, and how to turn everything off.

## Acceptance Criteria

Unless one says otherwise, each criterion is checked against a local stand-in for
the provider that counts the requests it gets.

The level:

- [ ] A template with `stability: stable` in a `decider` block and one with
  `stability: experimental` on a criterion both compile; `stability: beta` in
  either place fails and the message names `stable` and `experimental`. (R1)
- [ ] On the `experimental` setting, a question with every answer in `auto` and no
  level is asked and recorded, and the agent still answers it. A `veto`
  criterion with no level that gets a fail doesn't block. (R2, R3)
- [ ] The compiled output and hash of every existing template fixture without a
  level are byte for byte what they were. (R3)
- [ ] On the `stable` setting, a confident answer of a stable question routes the
  run, and a fail on a stable criterion blocks the state. (R4)
- [ ] On both the `stable` and the `experimental` setting, a confident answer
  marked `never` in a stable question leaves the question to the agent. (R5)
- [ ] For each of `off`, `shadow` and `auto` beside each level, the compiler
  refuses the template and the message says what to write instead. The same
  holds for `shadow` and `veto` on a criterion beside each level. `never` beside
  each level compiles. (R6)
- [ ] A stable question with an answer that can route to a terminal state, a
  transition needing confirmation or a gated transition doesn't compile unless
  that answer is `never`, and the message says to mark it `never`. An answer
  below its threshold doesn't act. A stable answer whose target breaks one of
  those rules only at run time doesn't act. (R7)
- [ ] A state with one stable and one experimental question doesn't compile, nor
  does one with a stable question and one naming no level. A check with a stable
  and an experimental criterion compiles, and only the stable one can block. (R8)

The setting:

- [ ] A sample workflow with one stable and one experimental question is run at
  each setting. The stand-in gets a request for the stable question only on
  `stable`, for both on `experimental`, and none on `none`. The stable answer
  acts on the first two and the experimental one on neither. (R10)
- [ ] The same run with nothing set and a key present matches the run on
  `stable`. (R9)
- [ ] With the setting given only by `KOTO_CLASSIFIER_STABILITY`, and only by the
  user's file, the result is the value given; with both, the environment's
  wins. (R9)
- [ ] For every pair of a user's setting and a repository's setting, the result is
  the lower of the two. A key, endpoint or time limit in the repository's file is
  ignored with today's warning. (R11)
- [ ] A misspelled value in each place gives `none` and one warning naming the
  place; `KOTO_CLASSIFIER_STABILITY=` changes nothing. (R12)
- [ ] `koto config set`, `get`, `list` and `unset` round-trip the setting in the
  user's and the repository's file, and refuse other values. `get` prints
  `stable` with nothing set, and `none` when only an old `decider.mode = shadow`
  is set. (R13)

Old settings:

- [ ] Each row below gives the stated result, by its own test. "Old" is
  `KOTO_DECIDER` or `decider.mode`, "new" is `KOTO_CLASSIFIER_STABILITY` or
  `classifier.stability`. (R14, R15)

  | # | Environment | User's file | Repository's file | Result |
  |---|---|---|---|---|
  | 1 | nothing | old `off` | nothing | `none` |
  | 2 | nothing | old `shadow` | nothing | `none` |
  | 3 | nothing | old `auto` | nothing | `stable` |
  | 4 | old `shadow` | nothing | nothing | `none` |
  | 5 | old `auto` | nothing | nothing | `stable` |
  | 6 | old `auto` | new `none` | nothing | `none` |
  | 7 | old `auto` | new `experimental` | nothing | `stable` |
  | 8 | old `shadow` | new `experimental` | nothing | `none` |
  | 9 | old `off` | new `experimental` | nothing | `none` |
  | 10 | new `experimental` | old `off` | nothing | `experimental` |
  | 11 | nothing | old `shadow`, new `experimental` | nothing | `experimental` |
  | 12 | old `shadow`, new `experimental` | nothing | nothing | `experimental` |
  | 13 | old `off`, new `experimental` | nothing | nothing | `none` |
  | 14 | old `auto` | old `off` | nothing | `stable` |
  | 15 | nothing | new `experimental` | old `shadow` | `none` |
  | 16 | nothing | new `experimental` | old `off` | `none` |
  | 17 | nothing | new `experimental` | old `auto` | `experimental` |
  | 18 | new `experimental` | nothing | new `stable` | `stable` |
  | 19 | nothing | new `none` | new `experimental` | `none` |
  | 20 | nothing | new `experimental` | old `off`, new `experimental` | `experimental` |

- [ ] A test that fails on the code before this change shows that with an old
  `shadow` set and a key present, nothing is asked and no answer acts. (R14)
- [ ] With `none` in effect and a key set, `koto next` on a state holding a use
  prints exactly one line about it. The line names the old setting and the new
  one when an old value caused it. `koto next` on a state with no use prints
  nothing about it, and so does every setting other than `none`, and `none`
  without a key. (R16)

Experimental uses in a run:

- [ ] For a workflow holding experimental questions and checks, the states
  visited and the responses the agent gets are the same on `stable` and
  `experimental`, for a pass, a fail, a low-confidence answer, a timeout and an
  error from the stand-in. (R17)
- [ ] For every reason a criterion can go without a verdict, an experimental one
  leaves the state free to go on and leaves a record holding the reason, and a
  stable one still waits for the agent. (R18)
- [ ] With a stand-in that never replies, a `koto next` reaching several
  experimental uses makes one experimental call and returns within one call's time
  limit plus the time the same command takes without them. With another process
  holding the classifier's lock, the experimental uses are recorded as having no
  answer and the command doesn't wait. (R19)
- [ ] A command that reaches more experimental uses than today's call limit, and
  then a stable one, asks the stable one. (R20)

Records:

- [ ] After an experimental question, the exported record of the agent's
  submission holds the agent's answer, the classifier's answer and
  `koto.classifier.stability` set to `experimental`. When the call timed out, the
  classifier's answer in it is `no_answer`. (R21, R22)
- [ ] Every exported record type that describes a consultation, a check's verdict,
  a handover to the agent or an agent's answer to one carries the level, `stable`
  or `experimental`, and the journal's reference page documents it. (R22)
- [ ] An experimental criterion's exported record holds the verdict or the reason
  for none, the session and the visit, and no agent answer. The guide and the
  journal's reference page each say what it is compared with. (R23)
- [ ] The run-journal tests for existing attributes pass with their values
  unchanged, and a session log and a ledger written by the previous release are
  read without error. (R24)
- [ ] `koto decider report --fixtures` runs on `stable` and on `experimental`, and
  on `none` exits as it does today for a user who hasn't opted in, naming the new
  setting. Its text doesn't tell the reader to change a mode to `auto`. (R25)

Compatibility and documentation:

- [ ] Real binaries of koto 0.12.2, 0.59.1 and the latest release are each given a
  template with a level on a question and one with a level on a criterion, with a
  key set and `KOTO_DECIDER=auto`. None sends a request. The output of each is
  shown in the pull request. (R26)
- [ ] A session started by the new koto is continued by 0.59.1 and by the latest
  release with a key and only the new setting set. Neither sends a request. (R27)
- [ ] A search of the change's added names finds none containing "decider", and a
  search of the shipped templates finds none naming `stability: stable`. (R28, R29)
- [ ] The guide pages, reference pages and skills listed in the plan are updated,
  the documentation tests pass, the evals that described promotion by mode are
  rewritten, and the changelog entry covers the four points in R30. (R30)

## Out of Scope

- **Making any use stable.** Each promotion is a person's own decision, on that
  use's figures.
- **A record of who promoted a use and when.** It matters only once promotions
  start.
- **Holding back a share of stable answers** to keep measuring them. That is a
  question about uses that already count.
- **Dashboards or reports over exported records.** They belong to whoever
  collects them.
- **Renaming what exists.** Settings, records and template wording that say
  "decider" stay, because templates and stored records depend on them.
- **Templates of projects that use koto.** Each project adds levels on its own
  schedule.

## Known Limitations

- On the day this ships nothing is stable, so a key alone asks nothing. A user
  whose answers counted before loses that until uses are promoted.
- A template that names a level needs a koto that knows levels. A project that
  adds one has to raise the lowest koto version it supports first, which its
  users on older versions pay for.
- When the agent leaves a visit with `koto next --to`, the exported records don't
  say so. The question's record shows the classifier's answer with no decision
  beside it, which looks the same as a run that stopped there. The local ledger
  does tell the two apart.
- A classifier answer below its confidence threshold is recorded as below it, not
  as the value it leaned towards, because the existing attribute means that.
- Several experimental criteria on one state are asked one after another, so
  answered calls add up. The limit is on each call, not on their sum.

## Decisions and Trade-offs

- **The level decides, not the answer's mode.** An alternative was to let the
  level cap the modes and keep both. Two controls for one question make an author
  work out which wins, so naming a level replaces the modes, and only `never`
  stays because it removes an answer from acting for good.
- **A use without a level is a trial.** The alternative was to read `auto` or
  `veto` as proven. Those say what an author wanted, not that anyone measured it,
  so an old template can't promote itself.
- **Old `shadow` means off, not trials.** Keeping it as trials would have sent
  questions on the strength of a choice made before levels existed. The cost is
  that people who were recording have to choose again, and the one line tells
  them.
- **`KOTO_DECIDER=off` beats even a new setting beside it.** By the general rule
  the new one would win. A documented off switch that stops working is the worse
  surprise, and this errs towards sending nothing.
- **A key alone now turns on stable uses.** Before, a key without a mode did
  nothing. The default exists so that a user gets proven answers with no second
  step, and nothing is stable until a person says so.
- **A trial check has no agent answer.** Asking the agent to grade it as well
  would give a true comparison and would also change the run it is meant to leave
  alone. The weaker comparison was chosen over that.
