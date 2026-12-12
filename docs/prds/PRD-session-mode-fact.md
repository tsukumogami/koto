---
schema: prd/v1
status: Draft
problem: |
  An agent session's mode, auto or interactive, has no home in koto. It lives
  only in a session watcher's private record, which a person or skill working
  in a koto-driven session can't update, and a watcher deciding whether to
  unstick a session on a dialog can't tell that the session is waiting on its
  own open question to a person, so it may dismiss a dialog meant for a
  person, and nothing wakes the session once that question is answered.
goals: |
  koto records each agent session's mode with who set it and when, keyed by
  the runner's session id, and answers a one-session read in under two
  seconds on a store of several thousand sessions. A watcher connected to koto
  through a configured command follows koto's mode by its next pass, leaves a
  session standing on the dialog for its own open question to a person, and
  wakes it with a message saying so once the question is answered on the same
  host. koto works the same with no watcher and never names one.
upstream: docs/briefs/BRIEF-session-mode-fact.md
motivating_context: |
  niwa records a dispatched session's mode (tsukumogami/niwa#697) and gets a
  session stuck on a dialog moving again (tsukumogami/niwa#696,
  tsukumogami/niwa#778). Its draft workspace-answers contract
  (tsukumogami/niwa#783) lets a workspace point niwa's questions about a
  session at a command, but makes every answer additive, so a command can
  only hold a session back. This PRD needs koto's mode answer to have the
  final say, so it states the contract changes that takes.
---

# PRD: session-mode-fact

## Status

Draft

## Problem Statement

Every agent session has a mode, even when nobody wrote it down: either a
person is there and expected to answer what the session asks, or the session
is meant to carry on alone. koto keeps an anchor for each agent session, named
after the runner's session id, and it keeps the questions a session has raised
and who each one waits on. It does not keep the mode.

niwa keeps it instead, for the sessions it dispatched, and niwa's session
watcher reads that record on every pass to decide whether a dispatched session
standing on a permission prompt or a question dialog is left standing or got
moving. On an armed host the watcher acts with nobody watching: it stops the
session, which declines every open call, and wakes it with a fixed message.
That leaves three gaps.

1. A person, or a skill acting on what a person typed, who changes the mode
   from inside a koto-driven session has nowhere durable to record it that the
   session, its successor and the watcher can all read back.
2. A session that recorded a question to a person in koto, and then stands on
   a question dialog asking it, looks to the watcher like any other stuck
   session. On an armed host the watcher can dismiss the very dialog a person
   is meant to answer.
3. When that question is answered, nothing reaches the waiting session. Worse,
   if the watcher does wake it, its fixed message says no question was
   answered.

koto is used without niwa, so whatever it records has to make sense with no
watcher present, and koto may not name niwa anywhere a user sees. niwa, for
its part, must not read koto's store: koto's storage changes between releases
and may live in a shared bucket. The draft workspace-answers contract
(tsukumogami/niwa#783) gives niwa a way to ask a configured command about a
session, but only ever lets that command hold a session back, which is less
than this feature needs.

## Goals

- A person or agent sets a session's mode in koto and reads it back, with who
  set it and when, and the record follows the session across a resume or a
  `/clear` that gives it a new runner id.
- A workspace owner who connects niwa's questions to koto sees niwa follow
  koto's mode, with koto named as the source, and koto has the final say.
- A session standing on the dialog for its own open question to a person is
  left standing, and answering that question on the same host wakes the
  session and tells it so. Nothing answers or approves a dialog for anyone.
- Someone using koto with no watcher gets the same mode record and open
  question list, and nothing in koto names a watcher.

## User Stories

- As a workspace owner supervising an auto session, I want to set its mode to
  interactive through koto, so that the watcher leaves its next dialog for me
  and anyone asking koto sees that I set it and when.
- As an auto worker that hits a decision it can't make, I want to record the
  question in koto as open to the owner and ask it, so that the watcher leaves
  my dialog standing and I'm woken and told when the owner answers.
- As the owner answering that question on the same host, I want the waiting
  session to carry on without me having to find it and nudge it.
- As a developer using koto with no watcher, I want to set and read a
  session's mode and list its open questions, so that I get the record without
  any particular watcher installed.
- As the person running a host with several thousand koto sessions, I want a
  one-session mode read to stay under two seconds, so that a watcher can ask on
  every pass without falling behind.

## Requirements

### Functional

**R1. A mode record per agent session.** koto records, for each agent session,
its mode (`auto` or `interactive`), who set it (`person` or `agent`, or that it
is a starting value a caller supplied), a short label the caller gives for the
route the change came by, and the time it was set. The record is keyed by the
runner's session id, never by a process.

**R2. Setting the mode.** A koto command sets a session's mode by its runner
session id, recording the fields in R1. Setting the same mode again updates
who and when. A session koto holds no anchor for is refused with a koto error
code, and the record is unchanged.

**R3. Reading the mode.** A koto command reads one session's mode by its runner
session id and prints the mode, who set it, the route label and when, as
versioned JSON. A session with no record reads as unrecorded, distinctly from a
read that failed.

**R4. The record follows the session.** A mode set before a resume or a
`/clear` that gives the session a new runner id is the mode read under the new
id, until the mode is set again under the new id.

**R5. A starting value.** A read may carry a starting value: a mode, who set
it and when. When koto holds no record for the session, it records the starting
value as the session's first record, marked as a starting value, and answers
with it. When koto holds a record, the starting value is ignored and koto's
record is the answer.

**R6. Open questions for one session.** A koto command lists, for one runner
session id, the questions that session (or its earlier ids under R4) raised and
that wait on a person now, and, given the call id of a question dialog the
session stands on, says whether that dialog asks one of them.

**R7. Answered on this host.** A koto command says, for one runner session id,
which of its questions to a person were answered on this host since a given
time, and which since-answered ones were answered elsewhere. A question closed
without a person's answer (withdrawn or made moot) is reported as closed, not
answered.

**R8. Answers to the watcher's questions.** In a workspace that connects
niwa's questions to koto, one koto call per question gives the configured
command everything it needs to answer:

- `mode`: koto's mode for the session under R3 and R5, with who set it and
  when.
- `leave-standing`: leave the dialog standing, with a reason naming the open
  question, when the session stands on a question dialog that asks one of its
  open questions to a person (R6); go otherwise. An open question doesn't
  shield a permission prompt or a dialog asking anything else.
- `reason-gone`: gone, marked as answered, when that question was answered on
  this host (R7); gone, unmarked, when it closed any other way or was answered
  elsewhere; standing while it is still open.

**R9. koto has the final say on mode.** In a workspace that opts in, the
watcher takes koto's answer to `mode` in place of its own record, in both
directions: a session niwa records as interactive is treated as auto when koto
says auto, and the reverse. niwa's own record only supplies the starting value
under R5. This needs changes to the draft contract, listed in R13.

**R10. A mode switched through niwa after dispatch reaches koto.** In a
workspace that opts in to R9, a mode change made through niwa after dispatch
is recorded in koto before niwa records it, with who set it and the route
label, or it is refused and neither record changes.

**R11. A wake that says the question was answered.** When the watcher gets a
session moving because its question to a person was answered on this host, the
message the session receives says its question was answered and where to read
the answer. The message is fixed text niwa writes; nothing a command returns
reaches the session.

**R12. koto never names niwa.** With niwa absent, setting and reading a mode
and listing open questions all work, and no koto command name, help text,
output or error names niwa. The one existing help mention is removed.

**R13. Contract changes sent to niwa's contract owner.** The draft contract
(tsukumogami/niwa#783) needs these changes for R8 to R11. This PRD names them;
niwa makes them.

1. An opt-in setting on the `mode` question that makes its answer final, and
   with it, the `mode` question asked before niwa's own `interactive` row for
   any session niwa would otherwise act on if it were auto.
2. niwa's own recorded mode, who set it and when, carried in the `mode`
   request as the starting value.
3. The mode niwa shows for a session in an opted-in workspace is the last
   answer koto gave, naming koto's command as its source, and the watcher asks
   `mode` on every pass for every dispatched session it shows, not only those
   it is about to act on.
4. A closed qualifier on a `reason-gone` answer of `gone` saying the reason
   went because the question was answered, mapped to a second fixed wake
   message.
5. A configured command niwa runs before it records a mode change, refusing
   the change when the command fails; under the opt-in setting with no such
   command configured, niwa refuses the change.

### Non-functional

**R14. Read time.** On a host whose koto store holds 5,000 sessions, a mode
read (R3) and an open-question read (R6) for one session each finish in under
two seconds, and neither reads every session in the store.

**R15. No stale answers.** A mode set between two reads is the mode the second
read returns. koto caches no answer between calls.

**R16. Fail safe.** Any read that can't decide exits non-zero with a koto error
code and prints no answer, so the configured command reads it as a failure
and the watcher leaves the session alone.

**R17. Same-host only.** An answer that arrived through the shared bucket from
another host is never reported as answered on this host.

## Acceptance Criteria

- [ ] With niwa absent, a reviewer sets a session's mode to interactive by its
  runner session id, reads it back, and sees the mode, `person`, the route
  label and the time it was set; setting it to auto then reads auto with the
  new time.
- [ ] Setting a mode for a runner id koto holds no anchor for exits with a
  koto error code and leaves no record.
- [ ] A session never given a mode reads unrecorded; a read with a starting
  value of auto then reads auto marked as a starting value, and a second read
  with a starting value of interactive still reads auto.
- [ ] A mode set before a resume under a new runner id reads the same under
  the new id; setting it under the new id then reads the new value.
- [ ] A session that raised a question to a person lists it as open; given
  the call id of the question dialog asking it, the read says the dialog asks
  it; given the call id of a permission prompt or another question dialog, it
  says no.
- [ ] After the person answers that question on this host, the answered read
  reports it answered here; a copy of the same answer pulled from the bucket on
  a second host reports it answered elsewhere there; a question withdrawn by
  its raiser reports closed, not answered.
- [ ] `koto --help`, every subcommand's help and the output of every command
  used above contain no occurrence of "niwa", checked by a test that walks the
  help tree.
- [ ] On a store seeded with 5,000 sessions, a mode read and an open-question
  read for one session each finish in under two seconds, measured by a test or
  bench that fails above that bound.
- [ ] A mode set between two reads 1 second apart is returned by the second.
- [ ] A read against an unreadable store exits non-zero with a koto error code
  and prints no answer.
- [ ] In a workspace with the connection configured and the final-say setting
  on, a reviewer switches a session's mode through koto, and after niwa's next
  pass niwa reports the new mode naming koto's command as the source; asking
  koto, they see who set it and when.
- [ ] In the same workspace, a mode changed in koto between two passes is the
  mode the second pass acts on: a session switched to interactive between
  passes is left standing with reason `interactive` at the second pass.
- [ ] A session niwa records as interactive, which koto says is auto, standing
  on a permission prompt with nobody there past the dialog wait on an armed
  host, is got moving; the same session with the final-say setting off is
  left standing.
- [ ] An auto session that raised a question to the owner and stands on the
  question dialog asking it is left standing with a reason naming the
  question; a permission prompt the same session raises later is got moving.
- [ ] The owner answers that question on the same host; within two passes the
  session is woken, and the message it receives says its question was
  answered and where to read it, and contains no text from any command's
  output.
- [ ] The same question answered on another host and pulled through the bucket
  wakes nothing on this host.
- [ ] A mode change made through niwa after dispatch in an opted-in workspace
  shows in koto with who set it and the route label; with the configured
  command made to fail, the change is refused and neither niwa's nor koto's
  record changes.

## Out of Scope

- Building any of it in this scoping phase. Documents only.
- shirabe skills reading or setting the mode at their decision points, and how
  a skill tells that a person typed a turn; that is separate downstream work.
- koto verifying that a `person` attribution came from a turn a person typed.
  koto records the attribution its caller states; the rule that only a person
  may switch a session to interactive belongs to the callers.
- Answering, approving or dismissing any dialog on a session's behalf.
- Waking a session for an answer given on another host.
- A new kind of question record. Open questions are the escalation records
  koto already keeps.
- niwa reading koto's store, or any koto-specific code path in niwa outside
  the configured commands.
- Editing the draft contract itself: R13's changes go to niwa's contract
  owner.
- Changes to niwa's authority check, attempt and daily limits, the
  person-activity window, the dialog wait or arming.

## Known Limitations

- With the final-say setting on, a misconfigured koto record of auto lets the
  watcher get moving a session a person made interactive in niwa. The decision
  line names koto's command and the mode it answered, and every other check
  still runs, but the risk is real and is why the setting is opt-in.
- A wake for an answered question counts against the watcher's attempt and
  daily limits like any other act, so a session that asks many questions in a
  row can reach those limits.
- koto knows a dialog asks one of its questions only when the question was
  shown carrying koto's question tag. A question asked in free text, with no
  tag, doesn't shield its dialog.

## Decisions and Trade-offs

**koto's final say is an opt-in contract setting, not a rewrite of the
additive rule.** The draft contract makes every answer additive so a broken
command can only hold sessions back. Giving koto the final say needs one
exception, and scoping it to the `mode` question behind an explicit setting
keeps "nothing configured means no change" and "configured means additive"
true everywhere else. The alternative, a koto-specific path in niwa, was ruled
out by the decision that niwa reaches koto only through the contract.

**niwa's record supplies a starting value koto records once.** koto could
instead answer the starting value on every read without recording it, but then
koto's own read would show nothing for a session the watcher has been treating
as auto, and a skill reading koto would disagree with the watcher. Recording it
once makes koto's record the single answer from then on.

**Changes made through niwa reach koto through a configured command that runs
first.** The other options were to compare timestamps on every read, which
makes "newest wins" rather than "koto decides", or to refuse every mode change
through niwa, which strands people used to `niwa mode set`. Running a
configured command before niwa records, and refusing when it fails, keeps the
two records from disagreeing.

**koto keeps neutral reads and the workspace's command translates.** The
contract's request and answer name niwa, and koto may not. koto's commands
answer in koto's own terms and the workspace's configured command maps them to
the contract, one koto call per question.

**Same host means a person's answer this host verified.** koto already marks
an answer verified on the host that checked the person's prompt and treats
copies from the bucket as remote, so "answered here" reuses that rather than
inventing a new host identity.

**An open question shields only the dialog that asks it.** Shielding every
dialog of a session with an open question would let one question hold
permission prompts that have nothing to do with it, so the match is on the
question dialog's own call.
