---
schema: brief/v1
status: Accepted
problem: |
  A workflow can hand a routing question or a pass-or-fail check to a
  classifier, but nothing tells the user which of those uses have been proven.
  One switch covers them all, so a user either lets unproven answers steer a
  run or gives up the proven ones, and may pay for calls that change nothing.
outcome: |
  A user who supplies a key gets the classifier's proven answers and no others,
  with nothing else to choose. A user who wants to help prove new uses opts in,
  and their runs record the classifier's answer beside what the agent decided
  without that answer ever steering the run.
motivating_context: |
  koto's classifier uses are moving from trials to everyday runs. That makes
  the difference between a use that has earned trust and one that is still
  being measured something a user has to be able to see and act on.
---

# BRIEF: Stability levels for classifier uses

## Status

Accepted

Frames a level on each use of the classifier and a user setting for the levels
they accept. koto calls the classifier the "decider" in its existing names.

## Problem Statement

A koto workflow can let a classifier answer a question the agent would
otherwise answer, or grade a check the workflow declares. Some of those uses
have been measured against what agents actually decided. Others are new, and
nobody knows yet how often they're right.

The person running the workflow can't tell the two apart. They have a single
switch for the classifier, and it covers every use in every workflow they run.
Turn it on so that answers count, and an unproven question can send a run down
the wrong path. Turn on the recording setting instead, and the proven questions
stop saving any work: the user pays for each call and the agent still answers
everything itself.

The template author is stuck on the other side of the same switch. How much an
answer counts is declared answer by answer, inside the template, in terms of
mechanism. There's no way to say "this whole question is still a trial", and a
new question is one word away from steering its users' runs before anyone has
looked at its record.

Gathering that record is hard too. To judge a new use, someone has to compare
the classifier's answer with what the agent decided at the same point. Today
those two facts leave a run as separate records. koto can match them on the
machine that ran the workflow, but anyone reading records gathered from many
machines has to do it themselves. And an unproven check can stop a run to wait for an agent when the classifier
fails to answer.

## User Outcome

Someone who supplies a key and changes nothing else gets the classifier where
it has proven itself. Those answers count and save the agent the work. Uses
that are still on trial send nothing, cost nothing and don't touch the run.
Being measured isn't enough to count as proven: a person has to say so for each
use. On the day this ships nobody has, so at first a key alone asks nothing.

Someone who wants to help prove new uses says so once. Their runs then ask the
trial questions as well, keep the classifier's answer beside the agent's
decision, and proceed exactly as they would have without it. A maintainer
reading those records can see how often a use was right, and how often it gave
no answer at all, before deciding whether it has earned the user's trust.

Someone who wants none of it turns the classifier off for good or for one
command. If they still have a key set, koto tells them it isn't being used.

An upgrade never makes the classifier do more than it did the day before.
Everything written so far counts as a trial until a person says otherwise.

## User Journeys

### A user runs a workflow with a key and no other setup

A developer adds a classifier key to their koto configuration because a
workflow's guide says it saves time. They start the workflow. It holds one
proven question and one on trial. The proven one is answered for them and the
run moves on; the trial one is put to their agent as if no classifier existed.
They never had to learn that a trial was there.

### A maintainer gathers evidence on a trial question

A workflow maintainer has added a question and wants to know whether the
classifier can be trusted with it. They opt in to trials on their own machine
and work normally for a week. The trial question never changes a run. Each time
it comes up, the run's records hold the classifier's answer next to the agent's
decision, or say that the classifier gave no answer. The maintainer reads those
records and has a basis for a decision.

### An author adds a new use to a template

A template author writes a new classifier question and says nothing about how
proven it is. It's treated as a trial, so none of its answers can steer a run
for anybody who picks the template up. If the author mixes the new level with
the older answer-by-answer wording, koto refuses the template and says what to
write instead, before any user meets it.

### An existing user upgrades

A developer had the classifier recording its answers under the old setting.
They upgrade koto and run the same workflow. No answer steers their run, no
trial question is asked behind their back, and one line tells them their old
setting now means off and what to choose to get trials back. A developer who
had let answers count finds that nothing is asked any more, because every
existing use is a trial until it's promoted. The release notes say so and say
how to opt back in to trials.

### A repository limits its contributors' runs

A team doesn't want trial questions sent from one repository, whatever its
contributors chose for themselves. The repository's own configuration lowers
what is accepted there. It can't raise a contributor's choice or supply a key,
so cloning a repository never turns a classifier on.

## Scope Boundary

**In scope:**

- A level on each classifier use, both routing questions and pass-or-fail
  checks, with a use that names none counting as a trial
- A user's choice of which levels they accept: proven only by default, trials
  as well, or nothing
- What each level may do in a run, including that a trial never steers or holds
  up a run
- How the older settings carry over, wherever they were set, without switching
  anything on
- What a repository's configuration may do to a contributor's choice
- The single warning for a key that isn't being used
- Records that let a reader compare a trial's answer with the agent's decision
  for a question, and with what happened next for a check, exported along with
  the run's other records
- What a koto released before this change does with a template that names a
  level
- The guides and reference pages that describe the classifier

**Out of scope:**

- Promoting any use. Every existing use stays a trial; each promotion is a
  person's separate decision, made on that use's own figures
- A record of who promoted a use and when, which only matters once promotions
  start
- Holding back a share of proven answers to keep measuring them, a separate
  question about uses that already count
- Dashboards or reports over the exported records, which belong to whoever
  collects them
- Renaming existing settings, records or template wording that say "decider",
  because templates and stored records already depend on them
- Changing the templates of any project that uses koto, which each project does
  on its own schedule

## References

- `docs/designs/current/DESIGN-koto-decider-checks.md`: classifier-graded checks
- `docs/designs/current/DESIGN-jev-decision-offload.md`: how a classifier came
  to answer routing questions
- `docs/designs/current/DESIGN-decider-fallback.md`: what a run does when the
  classifier gives no verdict
