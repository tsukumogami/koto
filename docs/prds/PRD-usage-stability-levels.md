---
schema: prd/v1
status: In Progress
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
absorbed:
  - docs/briefs/BRIEF-usage-stability-levels.md
---

# PRD: Stability levels for classifier uses

## Status

In Progress

Absorbed [BRIEF-usage-stability-levels](docs/briefs/BRIEF-usage-stability-levels.md); carried in Absorbed Brief.

## Absorbed Brief

The brief named in Status is folded into this section and its file was removed.

The feature was framed around trust. Some classifier uses have been measured
against what agents decided, others are new, and one switch covers both. So a
user either lets unproven answers steer a run or gives up the proven ones. The
framed outcome: a key alone brings proven answers, trials cost and send nothing
until a user opts in, and an opted-in run proceeds as it would have without them.
Being measured doesn't make a use proven; a person has to say so for each use,
and nobody has yet.

Five journeys exercise it. A user adds a key and never learns that a trial was
there. A maintainer opts in for a week and reads the classifier's answers beside
the agent's. An author writes a question without a level and can't steer anyone's
run. A user who was recording under the old setting upgrades, sees one line, and
finds that nothing is sent behind their back. A team lowers what its repository
accepts, and cloning a repository never turns a classifier on.

The framing builds on three existing designs:
`docs/designs/current/DESIGN-jev-decision-offload.md` for routing questions,
`docs/designs/current/DESIGN-koto-decider-checks.md` for checks, and
`docs/designs/current/DESIGN-decider-fallback.md` for what a run does when the
classifier gives no verdict.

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
- As a maintainer who has decided that a use is proven, I want to mark it stable
  in one place and be told at once if an answer in it could never act, so that the
  promotion does what I meant.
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
  gate. They hold when the template compiles and again when it runs.
- **R8.** A stable question holding an answer that could never act is a compile
  error that gives the reason. That covers an answer whose route R7 bans and an
  answer no transition accepts; the advice is to mark that answer `never` or call
  the use experimental. A stable question whose every answer is `never` is also an
  error, and there the advice is to call the use experimental.
- **R9.** All routing questions on one state have the same level. A state that
  mixes stable with experimental or unnamed is a compile error; experimental and
  unnamed together are not. Criteria of one check may differ.

**The setting**

- **R10.** The user setting is `classifier.stability` in koto's configuration and
  `KOTO_CLASSIFIER_STABILITY` in the environment, with the values `stable`,
  `experimental` and `none`. Unset everywhere, it is `stable`.
- **R11.** What runs follows this table. Running a use also needs a key and an
  endpoint that pass today's rules, which don't change.

  | Setting | Stable use | Experimental use |
  |---|---|---|
  | `stable` | asked, and its answer acts | not asked |
  | `experimental` | asked, and its answer acts | asked, recorded, never acts |
  | `none` | not asked | not asked |

- **R12.** A repository's configuration can lower the setting (`none` is lowest,
  then `stable`, then `experimental`) and can't raise it. It still can't supply a
  key, an endpoint or a time limit.
- **R13.** An unrecognized value of the new setting counts as `none` where it was
  set, with a warning that names the place and the allowed values. An empty
  environment variable counts as unset.
- **R14.** `koto config set`, `unset`, `get` and `list` handle
  `classifier.stability` in user and repository configuration. `get` and `list`
  both print the setting in effect after every place has been counted, `stable`
  when nothing sets it.

**Old settings**

- **R15.** `decider.mode` and `KOTO_DECIDER` keep working with these meanings:
  `off` and `shadow` mean `none`, and `auto` means `stable`. In a repository's
  configuration `off` and `shadow` cap the result at `none` and `auto` caps
  nothing. An unrecognized old value counts as `off` wherever it was set, with a
  warning, and an empty `KOTO_DECIDER` counts as unset, both as today.
- **R16.** An old setting never lets more through than it did before. When old
  and new settings meet:
  - A new setting wins over an old one in the same place or a lower one. The
    environment is above the user's file.
  - An old setting in a higher place can only lower a new one below it.
  - Between two old settings, the environment's replaces the user's, as today.
  - `KOTO_DECIDER=off` always gives `none`, even beside a new setting in the
    environment, because it's documented as the way to turn the classifier off
    for one command.
  - A repository's value, old or new, is then a cap on the result.
- **R17.** When the result is `none` and a classifier key is set, koto prints one
  line on standard error saying the key isn't being used. If an old setting produced the `none`,
  the same line says so and names the new setting. The line is printed at most
  once per command, and only by a command that reaches a state holding a use.
  No other combination of valid values adds a warning. A misspelled value keeps
  its own warning beside this line.

**What an experimental use may do to a run**

- **R18.** With an experimental use asked, the run takes the same path, and the
  agent gets the same response, as if the use hadn't been asked. The one
  difference is time.
- **R19.** An experimental criterion that gets no verdict, for any reason, is
  recorded with that reason and is passed over. It never holds the state and
  never asks the agent for an answer. A stable criterion keeps today's handover
  to the agent.
- **R20.** All the experimental uses one `koto next` reaches share one hard time
  limit of 2,000 ms. It covers everything they add: waiting for another koto
  process, running a check's extraction command, the calls, and any retry. When it
  runs out the run goes on. An extraction command still running then is ended
  together with the processes it started. Three limits hold there. On macOS koto can
  only end the command's process group, so a process that left the group keeps
  running. On Linux, when koto already had other processes below it before the
  command started, a process whose parent has gone and that koto never saw below
  the command is left alone, because it may not be the command's. On Linux, a
  command whose processes leave its group and keep starting new ones faster than
  koto can look may leave some of them behind; the result says so, unless koto had
  other processes below it before the command started. Stable uses keep
  today's limits, and so does an extraction command that a stable criterion of the
  same check needs. That one runs before the experimental criteria and its time
  isn't counted.
- **R21.** An experimental use that wasn't asked because the time or the number of
  calls ran out leaves a record saying it wasn't asked and which of the two ran
  out. That is told apart from every other reason for having no answer, by a new
  value of an attribute that already exists. A later `koto next` on the same visit
  doesn't ask such a question again. It may ask a criterion again, and the later
  record then stands for the visit. There is one exception, for every record of an
  experimental use, whether the use was asked or not. The record is lost when the
  command ends in an error or is killed before it is written, or when it can't be
  written. A later `koto next` may then ask the use again and send the same text
  again, each time the command ends that way. Except when it is killed, koto
  prints a warning. The run itself goes as it would on `stable`.
- **R22.** Experimental uses never take away from stable ones. Experimental calls
  have a limit of their own, the same size as today's, and a stable use is asked
  exactly when it would be on the `stable` setting. That holds when another
  process is busy with an experimental use too.

**The records**

- **R23.** For a question whose answer didn't act, the exported record of the
  agent's decision also holds the classifier's answer, in the existing attribute
  `koto.decider.answer` with its existing meaning. When the classifier gave none
  it holds `no_answer`, and when the time or the number of calls ran out first
  (R21) it says that instead. A question the setting, a missing key or a refused
  endpoint left out adds nothing to the agent's record.
- **R24.** Every exported record of a classifier consultation, and every record
  of what followed it, carries the level the use had, in a new attribute
  `koto.classifier.stability`. A use that names no level is recorded as
  `experimental`.
- **R25.** For a criterion, the exported record holds the classifier's verdict, or
  that there was none and why, with what identifies the visit it was made on, so
  that a reader can find what came next on that visit. koto records no agent
  answer for an experimental criterion, because none was asked. The documentation
  says the verdict is compared with what happened next in the run, not with an
  agent's decision, and that this is weaker evidence.
- **R26.** Existing attributes and stored records keep their names and meanings,
  and records written before this change can still be read.
- **R27.** `koto decider report` still reads the evidence of every use. Its
  fixture run works on the `stable` and `experimental` settings, needs a key as
  today, and is refused on `none`. Its advice speaks of making a use stable as a
  maintainer's decision, not of changing a mode. An answer to an experimental or
  unnamed question with no agent's decision beside it, for example because the agent
  left with `koto next --to`, counts neither as agreement nor as disagreement. The
  report shows it in a group of its own, "no decision recorded". An answer that an
  agent left behind that way still keeps its value from being proposed as stable, as
  today. Criteria keep their own table.

**Compatibility**

- **R28.** No koto released before this change asks a use from a template that
  names a level. It refuses the template, or ignores the use.
- **R29.** An older koto continuing a session that the new koto started asks no use
  that names a level and acts on none, even when its user's old setting is
  `shadow` or `auto`. It can still read that session's log. A use that names no
  level is treated by the older koto as it always was.

### Non-functional

- **R30.** No new command, setting, field, error, exported attribute or file name
  contains the word "decider". Names that exist stay as they are. The one new
  exported attribute is `koto.classifier.stability`.
- **R31.** The change makes no use stable, and after an upgrade nothing is asked on
  a machine where it wasn't asked before. No template shipped to users names
  `stability: stable`, apart from documentation examples and tests.
- **R32.** The guides, the reference pages, the three koto-skills and their evals
  describe the levels and the setting, and no page still says that a mode decides
  whether an answer acts. The guide and the release-note text both say:
  - what a key alone now does: with nothing else set, the text a stable use reads
    is sent to the provider;
  - what changes for someone who already had a setting, and how to get trials back;
  - how to turn everything off, for good and for one command;
  - why the setting says "classifier" while the template block is still
    `decider:`.

## Acceptance Criteria

Unless one says otherwise, each criterion is checked against a local stand-in for
the provider that counts the requests it gets. No test calls the real provider.

The **sample workflow** has a stable routing question with one answer marked
`never`, an experimental routing question, and a pass-or-fail check that names no
level.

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
  holds for `shadow` and `veto` on a criterion beside each level. An answer
  marked `never` beside each level compiles. (R6)
- [ ] A stable question with an answer that can route to a terminal state, a
  transition needing confirmation or a transition that also tests a gate doesn't
  compile unless that answer is `never`. The message names the rule that was
  broken and says to mark the answer `never` or call the use experimental. An answer below its threshold
  doesn't act. A stable answer whose target breaks one of
  those rules only at run time doesn't act. (R7)
- [ ] A stable question doesn't compile when one of its answers is accepted by no
  transition, or when every answer is `never`, and the message gives the reason.
  The design lists what the compiler already refused before this change. (R8)
- [ ] A state with one stable and one experimental question doesn't compile, nor
  does one with a stable question and one naming no level. One with an
  experimental question and one naming no level does. A check with a stable
  and an experimental criterion compiles, and only the stable one can block. (R9)

The setting:

- [ ] The sample workflow is run once at each setting, in a throwaway home with a
  key. On `stable` the stand-in gets a request for the stable question only. On
  `experimental` it gets one for each question and one for the check. On `none`
  it gets nothing. The stable answer acts on the first two settings; the
  experimental answer and the check's verdict act on none, a fail included. The
  run's output is shown in the pull request, and automated tests cover the same
  cases. (R2, R11)
- [ ] In the sample workflow, on `stable` and on `experimental`, when the stand-in
  gives the answer marked `never` the agent decides. (R5)
- [ ] The same run with nothing set and a key present matches the run on
  `stable`. (R10)
- [ ] With the setting given only by `KOTO_CLASSIFIER_STABILITY`, and only by the
  user's file, the result is the value given; with both, the environment's
  wins. (R10)
- [ ] For every pair of a user's setting and a repository's setting, the result is
  the lower of the two. With no user setting and a repository's `experimental` it
  is `stable`. A key, endpoint or time limit in the repository's file is
  ignored with today's warning. (R12)
- [ ] A misspelled value as the only setting, in each place, gives `none` and one warning naming the
  place; `KOTO_CLASSIFIER_STABILITY=` changes nothing. (R13)
- [ ] `koto config set` writes the setting to the chosen file and refuses other
  values, and `unset` removes it, checked by reading the file. `get` and `list`
  print `stable` with nothing set, `none` when only an old `decider.mode = shadow`
  is set, and `stable` when only the repository's file has a value and it is
  `experimental`. (R14)

Old settings:

- [ ] Each row below gives the stated result, by its own test. "Old" is
  `KOTO_DECIDER` or `decider.mode`, "new" is `KOTO_CLASSIFIER_STABILITY` or
  `classifier.stability`. (R15, R16)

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
  | 21 | nothing | nothing | new `experimental` | `stable` |
  | 22 | old, misspelled | nothing | nothing | `none` |
  | 23 | old, misspelled, and new `experimental` | nothing | nothing | `none` |
  | 24 | nothing | old, misspelled | nothing | `none` |
  | 25 | nothing | new `experimental` | old, misspelled | `none` |
  | 26 | old, empty | nothing | nothing | `stable` |
  | 27 | old `shadow` | new `stable` | nothing | `none` |
  | 28 | old `auto` | old `off`, new `experimental` | nothing | `stable` |

- [ ] A test that fails on the code before this change shows that with an old
  `shadow` set and a key present, nothing is asked and no answer acts, for a use
  with no level and for a stable one. (R15)
- [ ] With `none` in effect and a key set, `koto next` on a state holding a use
  prints exactly one line about it. The line names the old setting and the new
  one when an old value caused it. `koto next` on a state with no use prints
  nothing about it, and so does every setting other than `none`, and `none`
  without a key. (R17)

Experimental uses in a run:

- [ ] For a workflow holding experimental questions and checks, the states
  visited and the responses the agent gets are the same on `stable` and
  `experimental`, for a confident answer that differs from the agent's, a pass, a
  fail, a low-confidence answer, a timeout and an error from the stand-in. (R18)
- [ ] For every reason a criterion can go without a verdict, an experimental one
  leaves the state free to go on and leaves a record holding the reason, and a
  stable one still waits for the agent. (R19)
- [ ] One `koto next` that reaches several experimental uses adds at most 2,500 ms
  to the time the same command takes on `stable`, and the run goes on, in each of
  four cases: the stand-in never replies; another process holds the lock an
  experimental use needs; a check's extraction command sleeps for a minute; and
  one command meets a lock freed after 800 ms, an extraction that takes 800 ms and
  a stand-in that never replies.
  The 500 ms above the limit is the test's allowance for ending processes. (R20)
- [ ] An answer the stand-in gives after 1,500 ms to the only experimental use a
  command reaches is recorded. (R20)
- [ ] In a check with a stable and an experimental criterion whose extraction takes
  three seconds, the stable criterion is graded. (R20)
- [ ] After the slow extraction case, when koto had no other processes below it at
  the start, no process the extraction command started is still running on Linux,
  one that left the process group included. On macOS none of its process group is.
  When a server was already running below koto, the server and its child process
  still run. (R20)
- [ ] In a command that ends without an error, an experimental question and an
  experimental criterion that weren't asked in time each leave a record that says
  so, for a held lock, for a time limit already used up and for a call limit
  already used up. A use that was asked and timed out leaves a record that says it
  has no answer. The two are told apart by a documented value of an existing
  attribute. (R21)
- [ ] A `koto next` that asks an experimental use and then ends in an error before
  it writes its next event gives the same error as on `stable` and prints one
  warning that the record is lost, and the log holds no record of the use. The
  next `koto next` may ask it again. (R18, R21)
- [ ] A stable check whose first call fails is retried, and one that finds the lock
  held waits, as before this change, on both settings. (R20, R22)
- [ ] A command that reaches more experimental uses than today's call limit, and
  then a stable one, asks the stable one. So does a command whose experimental uses
  spent the whole time limit, and one that reaches a stable question while another
  process waits on an experimental call. (R22)

Records:

- [ ] After an experimental question, the exported record of the agent's
  submission holds the agent's answer, the classifier's answer and
  `koto.classifier.stability` set to `experimental`, for a question that names the
  level and for one that names none. When the call timed out, the classifier's
  answer in it is `no_answer`, and when it wasn't asked in time the record says
  that. For a stable question whose answer was `never`, the record holds that
  answer, and for one below its threshold it holds the attribute's existing value
  for that, both with the level `stable`. (R23, R24)
- [ ] On `stable` an experimental question the agent answers exports no classifier
  record and adds no classifier attribute to the agent's, and on `none` no
  question does. (R23)
- [ ] Every exported record type that describes a consultation, a check's verdict,
  a handover to the agent or an agent's answer to one carries the level, `stable`
  or `experimental`, and the journal's reference page documents it. (R24)
- [ ] An experimental criterion's exported record holds the verdict or the reason
  for none, the session and the visit, and no agent answer. A sample in the design
  shows it next to the record of what came next on the same visit. The guide and the
  journal's reference page each say what it is compared with. (R25)
- [ ] The run-journal tests for existing attributes pass with their values
  unchanged, and a session log and a ledger written by the previous release are
  read without error. (R26)
- [ ] `koto decider report --fixtures` runs on `stable` and on `experimental`, and
  on `none` exits as it does today for a user who hasn't opted in, naming the new
  setting. Its text doesn't tell the reader to change a mode to `auto`. A report over a
  ledger holding stable, experimental, unnamed and not-asked records counts the
  first three as it does today, apart from the group that follows, and leaves the
  last out of its comparison. An answer to an experimental or unnamed question with
  no agent's decision beside it is in the group "no decision recorded" and in
  neither the agreements nor the disagreements. Criteria keep their own table. (R27)

Compatibility and documentation:

- [ ] Real binaries of koto 0.12.2, 0.59.1 and the latest release are each given a
  template with a level on a question and one with a level on a criterion, with a
  key set and `KOTO_DECIDER=auto`. None sends a request. The output of each is
  shown in the pull request. (R28)
- [ ] A session the new koto started from a template holding a stable question, a
  stable criterion and an experimental one of each is continued by koto 0.59.1 and
  by the latest release, with a key and `KOTO_DECIDER` set to `shadow` and then to
  `auto`. Neither sends a request, neither lets an answer act, and the run goes
  on. (R29)
- [ ] Both older versions continue a session whose log holds a record of a use that
  wasn't asked in time. A use that names no level is asked by them as their own
  setting says. (R29)
- [ ] A search of the change's added names finds none containing "decider" and one
  new exported attribute, `koto.classifier.stability`. A search of the shipped
  templates finds none naming `stability: stable`. (R30, R31)
- [ ] With a key and each old setting in turn, or no setting, the templates koto
  ships and its existing fixtures cause no request. (R31)
- [ ] The guide pages, reference pages and skills listed in the plan are updated,
  the documentation tests pass, the evals that described promotion by mode are
  rewritten, a search of the documentation and skills finds no statement that a
  mode decides whether an answer acts, and the guide and the changelog entry each cover all four points in
  R32. (R32)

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
- A question that wasn't asked in time isn't asked again on that visit, so the
  agent's answer there has nothing to be compared with.
- An experimental use's record is lost when the command ends in an error or is
  killed first, and its text can then be sent again. If the same error comes back
  on every run, so does the request.
- On macOS a process that an extraction command moved out of its process group
  outlives the time limit, as it does today.
- On Linux, a command whose processes leave its group and keep starting new ones
  faster than koto can look may leave some of them behind; the result says so,
  unless koto had other processes below it before the command started.
- When the agent leaves a visit with `koto next --to`, the exported records don't
  say so. The question's record shows the classifier's answer with no decision
  beside it, which looks the same as a run that stopped there. The local ledger
  does tell the two apart.
- A classifier answer below its confidence threshold is recorded as below it, not
  as the value it leaned towards, because the existing attribute means that.
- The time limit is shared, so a state with many trial criteria, or a check that
  grades many units, will have some recorded as not asked in time. At the
  latency the guide publishes, about five calls fit.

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
- **One limit of 2,000 ms for all the trials in a command.** A limit per use would
  let the delay grow with the number of trials, and the user couldn't say what a
  trial costs them. The guide publishes a 95th-percentile latency under 400 ms for
  a call, so four calls, today's cap for one command, fit with room for a lock and
  an extraction command. It's also what one call may take today by default, so
  a command with trials waits no longer than one slow call already could.
- **A trial check has no agent answer.** Asking the agent to grade it as well
  would give a true comparison and would also change the run it is meant to leave
  alone. The weaker comparison was chosen over that.
