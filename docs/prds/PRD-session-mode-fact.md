---
schema: prd/v1
status: In Progress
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
absorbed:
  - docs/briefs/BRIEF-session-mode-fact.md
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

In Progress

Absorbed [BRIEF-session-mode-fact](docs/briefs/BRIEF-session-mode-fact.md); carried in Absorbed Brief.

## Absorbed Brief

The feature exists because an agent session's mode has no home in koto. It
lives only in a watcher's private record, which a person or skill working in
a koto-driven session can't update, and a watcher deciding whether to get a
stuck session moving can't tell that the session is standing on its own open
question to a person. So it may dismiss a dialog meant for a person, and
nothing wakes the session once the question is answered. This document's
Problem Statement states that in full.

The outcome it asked for is a mode that lives in koto with who set it and
when, a watcher that follows it and treats a session waiting on its own
question as waiting on purpose, a session woken and told when that question
is answered on the same host, and koto that works the same with no watcher.
That is this document's Goals. Its four journeys (a person switching a
session's mode and the watcher following, an auto session asking the owner a
question and waiting on purpose, koto used with no watcher, and a busy host
whose watcher asks on every pass) are the User Stories, with the busy host's
"a mode changed between two passes is acted on at the second" carried by
R15 and the criteria.

Its boundary kept the feature to koto's mode record and reads, the open
questions koto already keeps, and what a watcher needs to ask through a
configured command. It pushed out answering or approving any dialog on a
session's behalf, skills reading the mode, and changes to the watcher's own
checks and limits, and it left to this document how far koto's answer may
override the watcher's record.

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

Terms used below. A session's *runner id* is the session id its runner (the
agent harness) gives it. A session's *anchor* is the record koto keeps for one
runner id. A question *waits on a person* when it is an escalation in effect
whose current recipient is a person and that no answer, withdrawal or moot
entry has closed: the questions `koto decisions open --person` lists today.
*The watcher* is niwa's session watcher; *a pass* is one run of its decision
loop over the sessions it watches. *Opted in* means a workspace whose niwa
configuration points the `mode` question at a command with the final-say
setting of R13 on. A question's *identity* is the
`<raiser session id>/<decision id>` pair `koto decisions history` takes today.
*koto's tag* for a question is the short header koto already derives from that
identity and shows with the question when it is put to a person. The
contract's wire words (`auto`, `interactive`, `leave`, `go`, `gone`,
`standing`) are the draft contract's own. Command names and flags are the
design's to choose; the output fields named below are fixed here. Two niwa
terms appear in the criteria: an *armed* host is one where the owner has
switched the watcher on to act, and the *dialog wait* is how long niwa lets a
dialog stand before it may act on it; both are niwa settings.

### Functional

**R1. A mode record per agent session.** koto records, for each agent session,
its mode (`auto` or `interactive`); who set it (`person`, `agent`, or
`starting-value` for a value a caller supplied under R5); a route label the
caller gives, 1 to 64 characters from letters, digits, `.`, `_`, `:` and `-`;
and the time it was set, in RFC 3339 UTC with millisecond precision, taken
from koto's clock at the set. The record is keyed by the runner id, never by a process.

**R2. Setting the mode.** A koto command sets a session's mode by runner id,
recording the fields in R1. Setting a mode, the same one or another, replaces
who, the label and the time. A runner id koto holds no anchor for, a mode
other than `auto` or `interactive`, a setter other than `person` or `agent`,
or a malformed label is refused with exit 2 and a koto error code
(`no_anchor` for the first, `invalid_value` for the rest), and no record
changes. A store koto can't write is refused with exit 3 and
`store_unreadable`, and no record changes. Two sets for the same session never
interleave: the record holds one of them whole.

**R2a. A person setter is checked inside an agent session.** A set run inside
an agent session (the environment carries an id-shaped `CLAUDE_CODE_SESSION_ID`
or a `KOTO_ANCHOR`, koto's existing test for one) with setter `person` is
refused with exit 2 and `person_turn_required`, and no record changes, unless
the set targets that session's own chain (the session's own runner id or any
id before it in its R4 line) and the latest prompt in its transcript is
labelled a person's. The session's own runner id is `CLAUDE_CODE_SESSION_ID`
when it is id-shaped, else the runner id `KOTO_ANCHOR` names; when both are
set and differ, the set is refused. koto refuses when it can't be sure: the
transcript is missing, unreadable, over 8 MiB or not a Claude transcript, or
the latest prompt is a task notification, a message from another session or a
self-wake. The check reads origin labels and times, never message text.
Inside an agent session, any set, whatever its setter, that targets a runner
id outside the session's own chain is refused with exit 2 and
`other_session`, and no record changes: a session sets only its own mode. A
set with setter `agent` on the session's own chain is never refused, so an
agent may switch its own session to `auto` in any turn, replacing a person's
earlier record, and the record says `agent`; that is the callers' existing
rule too. A set run outside any agent session is taken as a person at a
shell.

**R3. Reading the mode.** A koto command reads one session's mode by runner id
and prints one JSON object: `v` (`1`), `runner_id`, `recorded` (`true` or
`false`), `source` (`koto` when the answer is koto's record, `caller` when it
is a starting value koto did not record), and, unless `recorded` is `false`
with no starting value given, `mode`, `set_by`, `label` and `set_at`. A read
that fails prints no such object (R16).

**R4. The record follows the session.** When a resume or a `/clear` gives a
session a new runner id, koto links the new anchor to the one before it, as it
does today, so each anchor has at most one predecessor and the chain is a
line. A read under an id with no record of its own returns the record of the
nearest id before it in that line that has one, however many re-keys it
spans. A set under the new id is then what reads under the new id; a set
under an old id changes only the old id's record.

**R5. A starting value.** A mode read may carry a starting value: a mode, a
setter (`person` or `agent`) and a time. When koto holds an anchor for the
session but no record in its chain, it records the starting value as the
session's first record, with `set_by` `starting-value`, label
`starting-value:<setter>`, and the starting value's own time converted to
UTC with millisecond precision, and answers with
it (`source` `koto`). When koto holds a record, the starting value is ignored.
When koto holds no anchor for the runner id, it records nothing and answers
with the starting value, `recorded` `false` and `source` `caller`, its
`set_by`, `label` and `set_at` the same as a recorded starting value's. A starting
value with a bad mode, a bad setter, or a time that isn't RFC 3339 is refused as R2 refuses a malformed
set. Two first reads racing with different starting values record one of
them, and both answer the recorded one.

**R6. Open questions for one session.** A koto command lists, for one runner
id, the questions raised by that session or by an earlier id in its R4 chain
that wait on a person, as a JSON object with `v` (`1`), `runner_id`,
`anchored` and `questions`, each entry carrying its `identity`. Given the call
id of a dialog the session stands on, it adds `asked_by_dialog`: the identity
of the question that dialog asks, or null. A dialog asks a question when the
call's input, as the runner's transcript records it, carries koto's tag for
it; a call id that names no
call in the session asks none. A runner id with no anchor reads `anchored`
`false` and no questions, with exit 0.

**R7. How a session's questions closed.** A koto command takes one runner id
and, optionally, a time in RFC 3339 and a question identity, and lists the
questions raised by that session or its R4 chain that closed at or after that
time (any time when none is given), restricted to that identity when one is
given. It prints `v` (`1`), `runner_id`, `anchored` and `closed`, each entry
with `identity`, `closed_at` and `how`: `answered-here` for a person's answer
this host verified, `answered-elsewhere` for a person's answer this host did
not verify, and `closed` for a withdrawal, a moot entry or any other close
without a person's answer. A question closed before the time is not listed. A
runner id with no anchor reads `anchored` `false` and an empty list. Given an
identity, it also prints `question`: `closed` when that question is listed,
`waiting` when it is raised by the chain and still open, or `unknown` when the
chain raised no question with that identity. A malformed time or identity,
here or in R6, is refused with exit 2 and `invalid_value`.

**R8. Reads enough for the watcher's questions.** Each of the watcher's three
questions can be answered from one koto command's output, by a configured
command that maps koto's output to the draft contract's words:

- `mode`: R3's read, with R5's starting value taken from the request;
  `mode` maps to `auto` or `interactive`.
- `leave-standing`: R6's read given the dialog's call id. A non-null
  `asked_by_dialog` maps to `leave`, with the identity, exactly, as reason;
  null maps to `go`. An open question doesn't shield a permission prompt or a
  question dialog asking something else.
- `reason-gone`: the request carries the reason given at `leave-standing`,
  which holds the question's identity. R7's read for that identity, with no
  time, decides it: `answered-here` maps to `gone` with the answered
  qualifier of R13; `answered-elsewhere` and `closed` map to `gone` without
  it; `question` `waiting` maps to `standing`; `question` `unknown` maps to
  `gone` without the qualifier.

**R9. koto has the final say on mode.** In an opted-in workspace the watcher
takes koto's answer to `mode` in place of its own record, in both directions:
a session niwa records as interactive is treated as auto when koto says auto,
and a session niwa records as auto is treated as interactive when koto says
interactive. niwa's own record only supplies the starting value under R5. A
`mode` command that fails leaves the session alone, whatever either record
says.

**R10. A mode switched through niwa reaches koto.** In an opted-in workspace,
a mode change made through niwa after dispatch runs a configured command that
records it in koto, under R2, before niwa records it. When that command fails,
or none is configured, niwa refuses the change, and neither record changes.

**R11. A wake that says the question was answered.** When the watcher gets a
session moving because its question to a person was answered on this host,
the message the session receives is fixed text, written by niwa, that holds
these three statements: a question the session was waiting on was answered;
nothing was approved; read the answer from the record where the question was
raised and carry on. No text a command returned reaches the session.
A question that closed any other way releases the dialog like any other
reason gone: the session is got moving, subject to niwa's other checks, with
niwa's existing message. A session has left the dialog when the watcher no
longer finds that call open in the session; a question answered after that,
or after the session ended, wakes nothing.

**R12. koto never names niwa.** With niwa absent, setting and reading a mode
and listing open questions all work, and no koto command name, help text,
output or error message names niwa. The one existing help mention, in the
help for `koto session anchor correct`, is removed.

**R13. Contract changes sent to niwa's contract owner.** The draft contract
(tsukumogami/niwa#783) needs these changes for R8 to R11. This PRD names them;
niwa makes them, and the niwa-side criteria below pass only once it has.

1. An opt-in final-say setting on the `mode` question. Under it the `mode`
   answer replaces niwa's recorded mode in both directions when the watcher
   decides, so for that decision the question is asked for every session the
   watcher would act on if its mode were auto, before niwa's own
   `interactive` row.
2. niwa's own recorded mode, who set it and when, carried in the `mode`
   request as the starting value.
3. Separately from that decision, for what niwa shows: in an opted-in
   workspace the watcher also asks `mode` once a pass for each dispatched
   session it shows, and niwa's view of a session shows the last answer,
   naming the configured command as its source. One answer per session per
   pass serves both uses.
4. A closed qualifier on a `reason-gone` answer of `gone` saying the question
   was answered, mapped to R11's message.
5. A configured command niwa runs before it records a mode change, under R10.

### Non-functional

**R14. Read time.** On a host whose koto store holds 5,000 sessions, a mode
read (R3), an open-question read (R6) and an answered read (R7) for one
session each finish in under two seconds on the CI runner koto's benches use,
and each opens only the sessions in the asked session's R4 chain and the
questions it raised, never every session in the store.

**R15. No stale answers.** koto caches no answer between invocations: a mode
set by one invocation is what the next read returns.

**R16. Fail safe.** A read that can't decide (a session directory it can't
read, a state log it can't parse) exits 3 with the koto error code
`store_unreadable` and prints no answer object, so the configured command
reads it as a failure and the watcher leaves the session alone.

**R17. Same-host only.** An answer that arrived through the shared bucket, or
was copied from another host, is never reported `answered-here`.

## Acceptance Criteria

koto's criteria run as koto's own tests, with no niwa installed, and inject
the clock where a criterion compares times. The niwa-side criteria run in
niwa's functional tests with a stub runner, a workspace whose configured
commands call koto, and the watcher's pass driven by the test, not by a
clock. A race criterion runs its pair of calls behind a barrier 100 times and
passes only if every run holds.

- [ ] A test sets a session's mode to interactive as `person` with label
  `test:cli` at time T1 and reads back `"v": 1`, `recorded` true, `source`
  `koto`, `interactive`, `person`, `test:cli` and T1; setting `auto` as
  `agent` at T2 then reads `auto`, `agent` and T2; setting `auto` again as
  `person` at T3 reads `person` and T3.
- [ ] Sets with mode `manual`, setter `robot`, an empty label, a 65-character
  label and a label holding a space each exit 2 with `invalid_value`; a set
  for a runner id with no anchor exits 2 with `no_anchor`; a set against a
  session directory made read-only exits 3 with `store_unreadable`; none
  changes the record.
- [ ] Inside an agent session, a set with setter `person` on the session's own
  chain succeeds when its transcript's latest prompt is labelled a person's,
  and exits 2 with `person_turn_required`, changing nothing, when that prompt
  is a task notification, a message from another session or a self-wake, when
  the transcript is missing or unreadable, or when the set targets another
  session's chain; a set with setter `agent` on the session's own chain
  succeeds in each case, a set with either setter on another session's chain
  exits 2 with `other_session`, and a set with setter `person` and neither
  variable in the environment succeeds.
- [ ] Two sets for one session racing with different values leave a record
  equal to one of them in every field.
- [ ] A set by one process is returned by a read in a new process started
  straight after it, and a read with a starting value made after that set
  returns the set, not the starting value.
- [ ] A session never given a mode reads `recorded` false with exit 0.
- [ ] With an anchor and no record, a read with starting value `auto`,
  `person`, T1 reads `auto`, `starting-value`, label `starting-value:person`
  and T1; a following read with starting value `interactive` still reads
  `auto`; two racing first reads with different starting values both answer
  the same, recorded, value.
- [ ] Starting values with mode `manual`, setter `robot`, or a time that isn't
  RFC 3339 each exit 2 with `invalid_value` and record nothing.
- [ ] For a runner id with no anchor, a read with starting value `interactive`
  answers `interactive` with `recorded` false and `source` `caller`, and a
  following read without one reads `recorded` false.
- [ ] A mode set under id A reads the same under B after a resume from A to B,
  and under C after a further `/clear` from B to C; with records under A and B,
  C reads B's; a set under C reads under C, and A still reads its own record.
- [ ] A session that raised a question to a person, then re-keyed, lists it
  under the new id; a question it raised to another session isn't listed; an
  answered one isn't listed; a runner id with no anchor reads `anchored` false
  and no questions.
- [ ] Given the call id of the question dialog asking it, the open-question
  read's `asked_by_dialog` is that question's identity; given the call id of a
  permission prompt, of a question dialog without koto's tag, or of no call in
  the session, it is null.
- [ ] With a person's answer on this host closing a question at T, the closed
  read lists it `answered-here` from T and from before T, and not from just
  after T; read for its identity with no time, it lists it `answered-here`.
- [ ] A second koto root with its own host id, sharing a test bucket with the
  first, reads the same answer, pulled from the bucket, as `answered-elsewhere`,
  and so does a copy of the answer placed in its store by hand; a question
  withdrawn by its raiser and one made moot each read `closed`.
- [ ] Given an identity, the closed read prints `question` `waiting` for a
  question still open, `unknown` for an identity the chain never raised, and
  `closed` for one that closed; a question raised under an earlier id and
  answered is listed under the session's new id; a malformed time or identity
  exits 2 with `invalid_value`.
- [ ] A set at a time with milliseconds reads back the same milliseconds.
- [ ] A test walks `koto --help` and every subcommand's help, runs every
  command above including each refusal, and finds no occurrence of "niwa",
  case-insensitively, in any of it.
- [ ] A bench on a store seeded with 5,000 sessions runs each of the three
  reads for one session under two seconds, and a test counting session
  directories opened sees only the asked session's chain.
- [ ] For each of the mode, open-question and closed reads, a run with the
  session directory made unreadable, and one with its state log truncated
  mid-line, exits 3 with `store_unreadable` and prints no answer object. The
  bench's time bound is a failure threshold; the directory count is the
  primary check.
- [ ] niwa-side: with the final-say setting on, a test sets a session's mode
  through koto, runs one pass, and finds niwa's view of the session showing
  the new mode with the configured command named as its source.
- [ ] niwa-side: a session niwa records as auto, which koto says is
  interactive, standing on a permission prompt, is left standing with reason
  `interactive`; switched to auto in koto, the next pass gets it moving.
- [ ] niwa-side: a session niwa records as interactive, which koto says is
  auto, standing on a permission prompt, with the watcher switched on for the
  host and the test clock moved past the watcher's configured wait for a
  dialog, is got moving; with the final-say setting off, it is left standing.
  One pass over the session makes exactly one `mode` call.
- [ ] niwa-side: with the `mode` command made to fail, a session standing on a
  permission prompt that either record calls auto is left standing.
- [ ] niwa-side: the first `mode` request for a session niwa dispatched as auto
  carries that mode, and koto then reads `auto` as `starting-value`.
- [ ] niwa-side: an auto session standing on the question dialog asking its
  question to the owner is left standing, with a reason holding the question's
  identity; while the question waits, each pass leaves it standing; a
  permission prompt the same session raises later is got moving.
- [ ] niwa-side: after the owner answers on this host, the next pass wakes the
  session with a message holding R11's three statements; a stub command whose
  output holds a hostile instruction leaves no trace of it in the message.
- [ ] niwa-side: a `reason-gone` call whose reason names an identity koto
  never saw gets `gone` without the answered qualifier.
- [ ] niwa-side: the same question withdrawn instead, or answered on another
  host and pulled through the bucket, is treated like any other reason gone:
  where niwa's other checks let it act, it wakes with niwa's existing message,
  never R11's; answered after the session left the dialog, or after it ended, it
  wakes nothing.
- [ ] niwa-side: a mode change through niwa in an opted-in workspace reads in
  koto with who set it and the label; with the configured command made to
  fail, or not configured, the change is refused and neither record changes.

## Out of Scope

- Building any of it in this scoping phase. Documents only.
- shirabe skills reading or setting the mode at their decision points, and how
  a skill tells that a person typed a turn; that is separate downstream work.
- koto verifying a `person` attribution made outside any agent session, or
  telling a prompt the watcher delivered from one a person typed (that needs
  the watcher's own records, which koto doesn't read). R2a is the whole of
  koto's check.
- Answering, approving or dismissing any dialog on a session's behalf.
- Telling a session its question was answered when the answer was given on
  another host, and waking it for an answer given after it left the dialog
  that asked the question.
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
once makes koto's record the single answer from then on. A session koto holds
no anchor for gets the starting value back unrecorded rather than a failure:
in an opted-in workspace most dispatched sessions may never touch koto, and a
failure there would leave every one of them alone for good.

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
