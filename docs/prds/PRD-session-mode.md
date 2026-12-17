---
schema: prd/v1
status: Draft
problem: |
  Whether an agent session is interactive is fixed at launch or kept in one
  watcher's private record. Nothing records in koto that the owner is in a
  session now in a way that lapses on its own when the program reporting it
  stops, so a crashed program can leave a session interactive forever, and a
  session with no record gets treated as unattended on a guess.
goals: |
  koto answers, for one session and in under two seconds on a store of 5,000
  sessions, whether it is interactive right now and why: a live lease a
  program renews, a mode the owner set by hand, activity a caller reported,
  or no record at all. A watcher connected through a configured command takes
  that answer as the session's mode, and works as before with koto absent.
upstream: docs/briefs/BRIEF-session-mode.md
motivating_context: |
  Two drafts proposed a home for a session's mode in koto,
  tsukumogami/koto#926 and tsukumogami/niwa#849. Both were written for a
  watcher feature that was later dropped. This PRD replaces koto#926's
  PRD-session-mode-fact around a mode that follows whether the owner is
  present, keeps one field from niwa#849 (whether a mode came from the launch
  or was set by hand), and drops koto#926's question and dialog reads, which
  now belong to the design of what a stopped session waits for.
---

# PRD: session-mode

## Status

Draft

## Problem Statement

Every agent session either has the owner in it, expected to answer what it
asks, or is meant to carry on alone. Three kinds of program act on that
difference without being able to see it reliably. A session watcher decides
whether to dismiss a dialog a session is stuck on. A removal rule decides
whether to keep a finished unit whose session someone is still using. A check
for sessions that stopped with nothing to wake them decides whether to push
one to carry on. Each gets it wrong in one of two directions: a session marked
interactive that nobody is in sits behind a dialog until someone notices, and
a session marked non-interactive that the owner is reading has its dialog
dismissed in front of them.

koto keeps an anchor for every agent session, keyed by the id its runner gives
it and linked across resumes and cleared contexts, but it keeps no mode. The
one record of a mode today is a launcher's, written once at launch. It doesn't
change as the owner moves from one session to another, and a person or skill
inside a koto-driven session can't update it.

A program acting for the owner, such as a desktop window that knows which
session the owner has open, could report that the owner is present. A report
that holds until someone retracts it is only as reliable as the program that
made it: when the program crashes, the session stays interactive forever and
nothing gets it moving. And a session nobody recorded a mode for is today read
by whatever default the reader picked, which for a watcher can mean its
dialogs get dismissed although a person may well be in it.

## Goals

- Any program reads from koto whether one session is interactive right now,
  with the reason and, for a program's report, which program.
- A program's report of the owner's presence lapses on its own when the
  program stops renewing it, so no program can leave a session interactive by
  dying.
- A mode the owner sets by hand counts on its own and stays until changed; the
  mode a session was launched with is recorded apart from it and never passes
  for the owner's choice.
- A session with no recorded mode reads as interactive, and the answer says
  that is why.
- A watcher connected to koto through a configured command takes koto's
  answer as the session's mode, falls back to its own record when koto isn't
  installed, and leaves a session alone when koto is installed but can't
  answer. With no such command configured, the watcher behaves exactly as
  today.
- koto works the same with no watcher, and nothing koto prints names one.

## User Stories

- As the owner looking at a session in a desktop window, I want the window to
  mark it interactive while I'm there and have that end by itself once I've
  left or the window has crashed, so that I'm never the reason a session sits
  stuck.
- As the owner, I want to set a session's mode by hand and have it stay that
  way until I change it, whatever my window reports, so that a session I
  pinned stays pinned.
- As the person running a host whose watcher acts while I'm away, I want each
  of the watcher's decisions to rest on the same answer koto gives, with its
  reason, so that I can tell afterwards why a dialog was dismissed or left.
- As a developer using koto with no watcher, I want an unrecorded session to
  read as interactive with "no record" as the reason, so that a skill doesn't
  treat my terminal session as unattended.
- As the author of a program acting for the owner, I want one command to take
  or renew a short report and one to end it, with a period I choose inside a
  fixed range, so that I don't have to clean up after a crash.

## Requirements

Terms used below. A session's *runner id* is the session id its runner (the
agent harness) gives it. Its *anchor* is the record koto keeps for one runner
id. Its *chain* is the line of anchors koto links when a resume or a cleared
context gives the session a new runner id, from the newest back to the first.
*Inside an agent session* means the environment carries an id-shaped
`CLAUDE_CODE_SESSION_ID` or a `KOTO_ANCHOR`, koto's existing test for one; a
command run anywhere else is *outside*. A *lease* is a program's report that
the owner is in a session, held under a *holder* name until an expiry time.
*Activity* is a time at which a caller says a person was active in a session.
*Interactive now* is the answer R8 defines. Command names and flags are the
design's to choose; the output fields named below are fixed here.

### Functional

**R1. A mode record per session.** koto records, for a session, its mode
(`auto` or `interactive`; `auto` is what this document otherwise calls
non-interactive); its origin (`launch` for the mode the session was launched
with, `hand` for a mode set afterwards); who set it (`person` or `agent`); a
label the caller gives, 1 to 64 characters from letters, digits, `.`, `_`, `:`
and `-`; and the time it was set, in RFC 3339 UTC with millisecond precision,
from koto's clock. The record is kept on the anchor of the runner id it was set
under, stays on the host it was set on, and is never sent to a shared bucket.

**R2. Setting the mode by hand.** A koto command sets a session's mode by
runner id with origin `hand`, recording the fields in R1. A set replaces the
anchor's record whole. A runner id koto holds no anchor for exits 2 with
`no_anchor`; a mode other than `auto` or `interactive`, a setter other than
`person` or `agent`, or a malformed label exits 2 with `invalid_value`; a store
koto can't write exits 3 with `store_unreadable`. In each case no record
changes. Two sets for one session never interleave: the record holds one of
them whole.

**R3. Who may set what.** Outside an agent session a set is taken as a person
at a shell, and either setter is accepted. Inside an agent session:

- a set whose target is not on the session's own chain exits 2 with
  `other_session`; the session's own runner id is `CLAUDE_CODE_SESSION_ID` when
  it is id-shaped, else the id `KOTO_ANCHOR` names, and a set where both are
  present and differ is refused the same way;
- a set with setter `person`, or with mode `interactive` whatever the setter,
  exits 2 with `person_turn_required` unless the latest prompt in the session's
  transcript is labelled a person's; koto refuses when it can't be sure (the
  transcript is missing, unreadable, over 8 MiB or not a Claude transcript, or
  the latest prompt is a task notification, a message from another session or
  a self-wake), and reads only origin labels and times, never message text;
- a set of `auto` with setter `agent` on the session's own chain is never
  refused, so an agent can always hand its session back to running alone.

No record changes on a refusal.

**R4. The launch value.** A caller outside an agent session supplies the mode
a session was launched with, with who chose it, when, and a label naming the
launcher. koto records it as the anchor's record with origin `launch` only when
no anchor in the session's chain holds a record; otherwise it is ignored. A
launch value never replaces a record. Two first launch values racing record
one of them. Inside an agent session a launch value is refused with exit 2 and
`other_session`.

**R4a. A launch `interactive` starts a lease for the person.** When koto
records a launch value of `interactive`, it also takes a lease on the person's
behalf, under R5, with the launch label as holder, starting at the launch
value's time (or koto's clock, if that is earlier) and lasting the launch
period of 900 seconds. The session reads interactive, because `lease`, from
the first read on. The lease isn't renewed by anything koto does: it holds
while the person's activity (R6) or a program's own lease takes over, and when
nobody arrives it lapses and the session reads auto, because `record`. The
launch mode is never a hand-set mode, so it never holds a session interactive
on its own past that period.

**R5. A lease.** A program outside an agent session takes or renews a lease on
a session by runner id, naming itself as holder (R1's label grammar) and a
period from 15 to 900 seconds, 120 when it gives none. The lease expires at
koto's clock time of the take or renewal plus the period; a renewal by the same
holder replaces its expiry, and the holder ends its lease at once by releasing
it. An anchor keeps at most 16 holders: expired leases are dropped on any
write, except that the one that expired last is kept as the anchor's lapsed
lease, replaced by the next to expire; a release is not a lapse. A take that would make a seventeenth live holder exits 2 with
`invalid_value`. A lease taken or released inside an agent session exits 2 with
`other_session`. A runner id with no anchor exits 2 with `no_anchor`. Nothing
needs to run for a lease to end: expiry is checked when the session is read.

**R5a. Nothing inside the session extends presence.** A lease lapses on
koto's clock alone. No command run inside an agent session can take, renew or
release a lease, report activity, supply a launch value or a caller's record
(R5, R6, R7), or set `interactive` without a person's turn (R3), so nothing
the agent does keeps its own session interactive.

**R6. Reported activity.** A caller outside an agent session reports that a
person was active in a session at a time, with a label. koto keeps the latest
time reported for the anchor, with its label, and ignores a report older than
the one it holds or more than 60 seconds ahead of its own clock. Inside an
agent session a report exits 2 with `other_session`. koto does not read
activity from a transcript itself: a prompt a program delivered on a runner's
command line is labelled exactly like a person's typing, and only the program
that delivered it can tell the two apart.

**R7. A caller's own record on a read.** A read may carry the caller's own
record of the session's mode (mode, origin, setter and time) and its latest
activity time. koto applies them as R4 and R6 would before it answers, with
one addition: a caller's record with origin `hand` that is strictly newer than
the record the chain holds replaces it, so a mode the owner set by hand
through another tool reaches koto on the next read. A read carrying a caller's
record or activity inside an agent session exits 2 with `other_session`. When
koto holds no anchor for the runner id, it records nothing and answers from
the caller's values alone, with `anchored` false and `source` `caller`.

**R8. Interactive now.** A read answers, for one runner id, whether the
session is interactive now, taking the first of these that holds:

1. the record is origin `hand` set by `person`: its mode, because `hand`;
2. a lease on the chain is live at the read: interactive, because `lease`;
3. the latest activity is within the read's activity window (1 to 86,400
   seconds, 900 when the reader gives none): interactive, because `activity`;
4. there is any other record (origin `launch`, or a `hand` record an agent
   set, which R3 allows only for `auto`): not interactive, because `record`;
5. there is no record: interactive, because `no-record`.

So a mode a person set by hand decides on its own, in either direction, and
no lease or activity overrides it until it is changed. An agent handing its
session back to `auto` replaces the record but doesn't outrank a lease. A lease or recent activity makes
a session interactive only where nobody set the mode by hand. A launch
`interactive` holds through its launch lease (R4a) and then reads not
interactive: the mode a session was launched in counts as a record, never as
the owner's choice.

**R9. The read's output.** The read prints one JSON object: `v` (`1`),
`runner_id`, `anchored`, `source` (`koto`, or `caller` under R7's no-anchor
case), `read_at`, `interactive` (`true` or `false`), `because` (`lease`,
`hand`, `activity`, `record` or `no-record`), `record` (the R1 fields, or null),
`leases` (the live leases, each with `holder` and `expires_at`, oldest expiry
first), `lapsed` (the lease that most recently expired on the chain, with
`holder` and `expired_at`, or null), and `activity` (`at` and `label`, or
null). With `lapsed` and `activity` together a reader tells a session whose
lease lapsed with nobody arriving (no activity after the lease began) from
one switched by hand (`because` `hand`). Every fact R8 looked at is
printed, not only the one that decided. A reader ignores members it doesn't
know: a later feature may add members to this object, so one read can carry
both this answer and what that feature records about the session.

**R10. The record follows the session.** A read under a runner id takes the
record, the leases and the activity each from the nearest anchor in its chain
that holds one, however many re-keys the chain spans. A set, a launch value, a
lease or an activity report under an id writes only that id's anchor. A walk
stops at 256 anchors; a longer chain exits 3 with `store_unreadable`.

**R11. Reads change nothing they don't name.** A read writes only what R7
lets a caller's values write. A read with no caller values writes nothing.

**R12. koto never names a watcher.** Setting, leasing, reporting and reading
all work with no watcher present, and no koto command name, help text, output
or error message names one. The one existing help mention, in the help for
`koto session anchor correct`, is removed.

**R13. A watcher's configured command.** A workspace connects a watcher's
`mode` question to koto with a command it owns, which runs one koto read per
question and maps the answer: `interactive` true to the watcher's
`interactive`, false to `auto`, with `because` and any lease holder passed on as
the answer's basis. The command passes the watcher's own record and activity
as R7's caller values. When koto isn't installed, the command answers from the
watcher's own record. When koto is installed and its read fails, the command
fails. No koto code knows the command exists.

**R14. What the watcher's side needs.** For R13 to have the effect the Goals
describe, the watcher's contract needs these changes. They belong to the
watcher, not to koto, and are listed here so its work can pick them up:

1. With a `mode` command configured, its answer is the session's mode in both
   directions for dialog handling and for the removal rule's keep check,
   asked before the watcher's own mode row. Configuring the command is the
   opt-in; with none configured nothing changes.
2. The `mode` request carries the watcher's own mode record (mode, origin,
   setter, time) and its latest person activity.
3. The `mode` answer may carry a basis and a holder. The watcher asks once
   per pass for each session it watches, records the last answer, and its
   view of a session shows that answer, its basis and the command as source.
4. A `mode` command that fails or times out leaves the session alone, records
   "can't tell" naming the session, leaves its dialog standing and keeps its
   unit.
5. A basis of `no-record` reads interactive for dialogs but is not, on its own,
   a reason to keep a unit; a live lease keeps a unit, and a lapsed one is no
   reason to keep it on its own.
6. The watcher's facts for a session tell a lapse from a switch: while a
   launch lease holds they read interactive with the lease and the time it
   lapses, and after it lapses with no activity since they read auto with the
   lease named and the time it lapsed with nobody arriving, apart from a
   session someone set `auto` by hand.

**R14a. A program's own prompts are never a person's activity.** The activity
a watcher passes under R14's second change counts only turns a person typed.
A prompt the watcher's own tool delivered into the session (a dispatch's
first prompt, a retask, a continuation, a resume with a prompt, or a wake
the watcher sent) is never reported as a person's activity, nor is a turn
the watcher can't attribute. koto counts whatever activity it is given, so
this line is held on the watcher's side, by the same ledger of its own
deliveries it already uses to tell its prompts from a person's.

**R14b. The dispatch-time mode and koto's read.** A watcher's record of the
mode a session was dispatched with is a launch value under R4, passed in the
`mode` request with origin `launch`. A session dispatched `interactive`
therefore reads interactive straight away, because `lease` with the
dispatcher's label as holder (R4a), before anyone types in it, and goes on
reading interactive while a person is active in it or a program leases it. If
nobody arrives within the launch period, it reads auto, because `record`. With
no `mode` command configured the watcher keeps reading its own dispatch-time
record as it does today.

### Non-functional

**R15. Read time.** On a host whose koto store holds 5,000 sessions, a read of
one session finishes in under two seconds on the runner koto's benches use, and
opens only the anchors in that session's chain.

**R16. No stale answers.** koto caches nothing between invocations: a set,
lease, release or report by one invocation is what the next read sees.

**R17. Fail safe.** A read that can't decide (an anchor it can't read, a
record it can't parse, a lock it can't take within five seconds) exits 3 with
`store_unreadable` and prints no answer object.

## Acceptance Criteria

koto's criteria run as koto's own tests, with no watcher installed, and inject
the clock wherever a criterion compares times. The watcher's criteria (the
last group) run in the watcher's own functional tests, with a stub runner and
a workspace whose configured `mode` command calls koto. A race criterion runs
its pair of calls behind a barrier 100 times and passes only if every run
holds.

Setting and reading:

- [ ] A test sets a session `interactive` as `person` with label `test:cli`
  from outside any agent session at T1, and the read prints `"v": 1`,
  `anchored` true, `source` `koto`, `interactive` true, `because` `hand`, and a
  record with `interactive`, `hand`, `person`, `test:cli` and T1 with its
  milliseconds; setting `auto` as `agent` at T2 then reads `interactive` false,
  `because` `record`, and a record with `auto`, `hand`, `agent` and T2;
  setting `auto` as `person` at T3 reads `because` `hand`; a lease taken then
  leaves it not interactive, and after a set of `auto` as `agent` the same
  lease reads `because` `lease`.
- [ ] Sets with mode `manual`, setter `robot`, an empty label, a 65-character
  label and a label holding a space each exit 2 with `invalid_value`; a set for
  a runner id with no anchor exits 2 with `no_anchor`; a set against an anchor
  made read-only exits 3 with `store_unreadable`; none changes the record.
- [ ] Inside an agent session: a set of `interactive` on the session's own
  chain succeeds when its transcript's latest prompt is labelled a person's,
  and exits 2 with `person_turn_required`, changing nothing, when that prompt
  is a task notification, a message from another session or a self-wake, or
  the transcript is missing; a set of `auto` as `agent` on its own chain
  succeeds in each of those cases; any set on another session's chain exits 2
  with `other_session`.
- [ ] Two sets for one session racing with different values leave a record
  equal to one of them in every field.
- [ ] A set by one process is what a read in a new process started straight
  after it prints.

Launch values and caller records:

- [ ] On an anchored session with no record, a launch value `auto`, `person`,
  T1 is recorded with origin `launch`, and the read prints `interactive` false,
  `because` `record`; a later launch value `interactive` changes nothing; two
  racing first launch values leave one recorded and both reads agreeing.
- [ ] A launch value `interactive` with label `dispatch` at T reads
  `interactive` true, `because` `lease`, holder `dispatch`, expiry T plus 900
  seconds; with the clock at T plus 901 and nothing else, it reads
  `interactive` false, `because` `record`. An activity report at T plus 600
  keeps it interactive at T plus 901, `because` `activity`.
- [ ] A read carrying a caller's `hand` record newer than koto's replaces it,
  and one older than koto's is ignored; a caller's `launch` record is ignored
  once a record exists.
- [ ] For a runner id with no anchor, a read carrying a caller's record
  `interactive`, `hand` prints `anchored` false, `source` `caller`, `interactive`
  true, `because` `hand`, and a following read with no caller values prints
  `because` `no-record`.
- [ ] A launch value, an activity report, a lease take, renewal or release,
  and a read carrying caller values, each run inside an agent session, exit 2
  with `other_session` and record nothing; with a lease taken from outside and
  every one of those attempted from inside before its expiry, the lease still
  lapses at its expiry.

Leases:

- [ ] A stand-in program takes a lease with holder `window:test` and period
  30 on an `auto` session; the read prints `interactive` true, `because`
  `lease`, and the holder with its expiry. With the clock moved 31 seconds on
  and nothing else run, the read prints `interactive` false, `because`
  `record`, and no live lease.
- [ ] Renewing the lease before it expires moves its expiry; releasing it
  makes the next read not interactive at once.
- [ ] A period of 14 or 901 exits 2 with `invalid_value`; a seventeenth live
  holder exits 2 with `invalid_value`; expired holders don't count toward the
  sixteen.
- [ ] A session set `interactive` by hand reads interactive, `because` `hand`;
  a lease taken and released on it, and one left to expire, leave it reading
  interactive, `because` `hand`, until a set of `auto` changes it.
- [ ] A session a person set `auto` by hand reads `interactive` false, `because` `hand`,
  while a lease is live and while activity is within the window.
- [ ] A lease left to expire reads, after expiry, `lapsed` with its holder and
  expiry time and `because` `record`; a lease released before expiry leaves
  `lapsed` as it was.

Activity:

- [ ] On an `auto` session, an activity report at T reads interactive,
  `because` `activity`, at T plus 899 seconds and not at T plus 901 with the
  default window; with a window of 60 it reads not interactive at T plus 61.
- [ ] A report older than the one held, or more than 60 seconds ahead of the
  clock, leaves the held activity unchanged.

No record:

- [ ] An anchored session with no record, no lease and no activity reads
  `interactive` true, `because` `no-record`, `record` null, and exits 0.

Chain and failures:

- [ ] A mode set under id A reads under B after a resume from A to B, and
  under C after a further cleared context from B to C; with records under A and
  B, C reads B's; a lease taken under A counts when reading C; a set under C
  reads under C, and A still reads its own record.
- [ ] For a read, a run with an anchor made unreadable, and one with its record
  truncated mid-object, exits 3 with `store_unreadable` and prints no answer
  object.
- [ ] A bench on a store seeded with 5,000 sessions reads one session in under
  two seconds, and a test counting anchors opened sees only the asked
  session's chain. The directory count is the primary check; the time bound is
  a failure threshold.
- [ ] A test walks `koto --help` and every subcommand's help, runs every
  command above including each refusal, and finds no occurrence of "niwa",
  case-insensitively, in any of it.

The watcher's criteria (pass only once the R14 changes land on the watcher's
side):

- [ ] With a stand-in program holding a lease on a dispatched session the
  watcher records as auto, the watcher's next pass shows the session
  interactive with the lease and its holder as basis, and leaves its dialog
  standing; once the program stops renewing and the period passes, a later
  pass shows it auto with no command run by anyone.
- [ ] A session a person typed in, with no program running, shows interactive
  in the watcher's view with basis `activity`, as koto's read does with the
  watcher's activity passed in.
- [ ] A session set `interactive` by hand shows interactive, and still shows it
  after a lease is taken and has lapsed, until it is set `auto`.
- [ ] A session with no recorded mode shows interactive with basis
  `no-record`, its dialog is left standing, and its finished unit is not kept
  for that reason alone.
- [ ] With `koto` removed from the command's path, the watcher's view and
  decisions follow the watcher's own record, and nothing logs an error.
- [ ] With koto installed and its read made to fail, a session standing on a
  dialog is left standing, its unit is kept, and the watcher's record says it
  can't tell, naming the session.
- [ ] With no `mode` command configured, the watcher's decisions on the same
  sessions are the same as before this change.
- [ ] For a session dispatched `interactive`, the watcher's facts read
  interactive with the dispatch lease and the time it lapses; after the test
  clock passes it with nobody typing, they read auto with the dispatch lease
  lapsed at that time with nobody arriving; a session set `auto` by hand
  reads as set by hand instead.
- [ ] A session dispatched `interactive` and set `interactive` by hand right
  after, and another set so after its dispatch lease lapsed, both read
  interactive, basis `hand`, past the launch period and with a lease taken and
  lapsed, until set `auto`.
- [ ] In a session dispatched `interactive`, the agent's own turns and tool
  calls, with no person typing, leave the dispatch lease lapsing at its
  original time.
- [ ] A session receives a dispatch's first prompt, a retask and a wake from
  the watcher, with no person typing; every `mode` request for it in the next
  passes carries no activity at or after those deliveries, and koto's read
  stays `because` `record`. A person's typed turn after them is carried as
  activity and reads `because` `activity`.
- [ ] A session dispatched `interactive`, with a `mode` command configured,
  shows interactive at once with basis `lease` and the dispatcher as holder,
  before anyone types in it, and its dialog is left standing; with the test
  clock moved past 900 seconds and nobody active, it shows auto with basis
  `record`; with no `mode` command configured the same session is left
  standing as interactive, as today.

## Out of Scope

- A question dialog's tie to an open question, the mark that says whether a
  need is blocking, and waking a session when its question is answered. Those
  are in the design of what a stopped session waits for; R9 leaves room for
  it to answer in the same read.
- Declining a permission prompt in a non-interactive session, and pushing a
  session that stopped with nothing to wake it. Both read this answer but are
  separate features.
- The desktop window learning when the owner is looking at a session and
  renewing leases.
- koto reading a person's activity from a transcript (R6 says why).
- Making the watcher's changes in R14, R14a and R14b inside koto. They land in
  the watcher's own repository as separate work.
- Recording a mode for a session in koto's store on another host, or syncing
  a mode, lease or activity through the shared bucket.
- The watcher's other checks, limits and windows.

## Known Limitations

- A lease is only as honest as its holder: any program outside an agent
  session can take one. koto refuses leases from inside an agent session, but
  it doesn't authenticate programs at the shell.
- A caller's activity report is trusted the same way. A watcher that counts
  its own delivered prompts as a person's activity will hold sessions it
  should get moving; telling the two apart stays the watcher's job.
- A launch `interactive` reads not interactive once its launch lease, any
  other lease and recent activity have all lapsed. A launcher that wants a
  session to stay interactive regardless has to
  set it by hand, which records the choice as a person's.
- The default lease period (120 seconds) means a crashed program's session
  goes on reading interactive for up to two minutes after the crash.

## Decisions and Trade-offs

**A lease with expiry checked at read time, not a flag something clears.** A
flag a program sets and clears is left set when the program dies. A lease
needs no cleanup and no background process: the reader compares the expiry to
the clock. The cost is that a program has to keep renewing, which a window
that already tracks focus can do on a timer.

**The launch value is a record, not a choice; a launch `interactive` is a
lease.** Recording origin apart from mode lets a reader tell the owner's
choice from a launcher's default. Making a launch `interactive` count as
interactive on its own would let every session launched that way stay exempt
forever with nobody in it, which is the failure the lease exists to prevent.
Reading it as auto from the start would dismiss dialogs while the person who
asked for the session is still on their way to it. A lease taken at launch
does neither: the session is interactive at once and stops being so on its
own if nobody comes. The 900 seconds cover opening a session someone just
dispatched, and match the longest period any program may hold (R5), so no
session stays exempt longer than fifteen minutes with nobody in it.

**No record reads interactive, with the reason given.** A session with no
record is most often one a person started by hand. Reading it as unattended
would let a watcher dismiss that person's dialogs. Giving `no-record` as the
reason lets a removal rule decline to keep a unit on that alone.

**Activity is reported, not read.** koto can read a transcript's origin labels,
but a runner labels a prompt delivered on its command line exactly like a
person's typing. The program that delivered it keeps a ledger of what it sent
and can tell; koto can't. So activity comes from a caller, and koto counts it
for a window.

**A caller's hand-set record newer than koto's wins.** Without it, the owner
setting a mode through the watcher's own command would leave koto's record
stale, and with R14's first change, koto's stale answer would override the
owner. Taking the newer hand-set record on the next read keeps the two in step
without the watcher calling koto before it records.

**One read, extensible.** The watcher asks per session on every pass, so
another feature's facts about the same session should arrive in the same
call. R9 fixes the members this feature needs and lets others add theirs.

**koto#926's question reads are dropped here.** Its reads of a session's open
questions, the tie between a dialog and a question, and the answered wake
belong to the design of what a stopped session waits for, which now owns the
blocking mark a dialog rule needs.
