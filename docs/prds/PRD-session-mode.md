---
schema: prd/v1
status: In Progress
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

In Progress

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
- As the owner who just dispatched a session to work with, I want it to read
  interactive from the moment it starts, for long enough to reach it, so that
  its first dialog isn't dismissed while I'm on my way; and if I never come, I
  want it to go back to running alone by itself.
- As an agent told to carry on alone, I want to hand my own session back to
  `auto` at any time and have that accepted and recorded as my change, without
  overriding a person who is actually there.
- As the person running a host whose watcher acts while I'm away, I want each
  of the watcher's decisions to rest on the same answer koto gives, with its
  reason, so that I can tell afterwards why a dialog was dismissed or left, and
  tell a session nobody came to from one someone switched.
- As the person running a host's removal rule, I want a finished unit kept
  while someone is actually in its session and not kept merely because nobody
  recorded a mode, so that the rule neither removes work in use nor hoards it.
- As a developer using koto with no watcher, I want an unrecorded session to
  read as interactive with "no record" as the reason, so that a skill doesn't
  treat my terminal session as unattended.
- As the author of a program acting for the owner, I want one command to take
  or renew a short report and one to end it, with a period I choose inside a
  fixed range, so that I don't have to clean up after a crash.

## Requirements

Terms used below. A session's *runner id* is the session id its runner (the
agent harness) gives it; it is *id-shaped* when it matches koto's anchor id
grammar. Its *anchor* is the record koto keeps for one runner id. Its *chain*
is the line of anchors koto links when a resume or a cleared context gives the
session a new runner id, from the newest back to the first. *Inside an agent
session* means the environment carries an id-shaped `CLAUDE_CODE_SESSION_ID`
or a `KOTO_ANCHOR`, koto's existing test for one; a command run anywhere else
is *outside*. A *lease* is a report that the owner is in a session, or may be
on the way to it, held under a *holder* name until an expiry time; a
*program lease* is one a program takes (R5), a *launch lease* is one koto
takes for a launch `interactive` (R4a). *Activity* is a time at which a caller
says a person was active in a session. A lease is *live* at a read when the
read's time is earlier than its expiry; activity is *recent* when the read's
time is earlier than the activity time plus the read's window. *Interactive
now* is the answer R8 defines. Command names and flags are the design's to
choose; the output fields named below are fixed here.

### Functional

**R1. A mode record per session.** koto records, for a session, its mode
(`auto` or `interactive`; `auto` is what this document otherwise calls
non-interactive); its origin (`launch` for the mode the session was launched
with, `hand` for a mode set afterwards); who set it (`person` or `agent`); a
label the caller gives, 1 to 64 characters from letters, digits, `.`, `_`, `:`
and `-`; and the time it was set, in RFC 3339 UTC with millisecond precision,
from koto's clock (a caller's record under R7 keeps the caller's time). The
record, the leases, the ended lease (R9) and the
activity are kept on the anchor of the runner id they were written under, stay
on the host they were written on, and are never sent to a shared bucket or
taken in when a bucket is imported.

**R2. Setting the mode by hand.** A koto command sets a session's mode by
runner id with origin `hand`, recording the fields in R1. A set replaces the
anchor's record whole. Setter `agent` may set only `auto`; an agent never
records `interactive`. A set of `auto` with setter `agent` also ends any live
launch lease on the chain (R4a), recorded as ended by the agent (R9); it
leaves program leases and activity as they are. It is accepted at any time
and recorded as the agent's change, and it is the session's mode wherever
nothing outranks it. It never replaces a person's `hand` record: when the
chain's record is one, koto keeps that record and stores the agent's switch
beside it as the anchor's agent switch (setter `agent`, label and time), which
the read prints (R9). A person's later set clears the agent switch.

**R2a. Errors.** Every write (a set, a launch value, a lease take, renewal or
release, an activity report, and a read's caller values under R7) is refused,
changing nothing, with:

- exit 2, `no_anchor`, when koto holds no anchor for the runner id (except a
  read, which answers under R7);
- exit 2, `invalid_value`, for a mode, origin or setter outside R1's values,
  setter `agent` with mode `interactive`, a malformed label or holder, a time
  that isn't RFC 3339, a lease period or activity window that isn't a whole
  number in its range, or a seventeenth live holder (R5);
- exit 2, `other_session` or `person_turn_required`, under R3 and R5a;
- exit 3, `store_unreadable`, when the store can't be read or written or the
  anchor's lock can't be taken within five seconds.

Errors print one JSON object naming the code. All writes to one anchor are
serialized: two writes of any kind racing on one anchor leave the state one of
them in sequence after the other would leave, never a mix.

**R3. Who may set what.** Outside an agent session a set is taken as a person
at a shell. Inside an agent session:

- the session's own runner id is `CLAUDE_CODE_SESSION_ID` when it is
  id-shaped, else the id `KOTO_ANCHOR` names; when both are present and name
  different ids, every write exits 2 with `other_session`;
- a set whose target is not on the session's own chain exits 2 with
  `other_session`;
- a set with setter `person` exits 2 with `person_turn_required` unless the
  latest user turn in the session's transcript carries no origin label but a
  person's (the design lists the labels koto treats as not a person's: task
  notifications, messages from other sessions, self-wakes, and any label koto
  doesn't know); koto also refuses when the transcript is missing, unreadable,
  over 8 MiB or not in the runner's transcript format, and it reads only each
  line's type, origin labels and time, never message text;
- a set of `auto` with setter `agent` on the session's own chain is never
  refused, so an agent can always hand its session back to running alone.

**R4. The launch value.** A caller outside an agent session supplies the mode
a session was launched with, who chose it, when, and a label naming the
launcher. koto records it as the record of the asked runner id's anchor, with
origin `launch` and koto's clock as the set time, only when no anchor in the
session's chain holds a record; otherwise it is ignored and the command exits
0. A launch value never replaces a record. Two first launch values racing
record one of them. Inside an agent session a launch value exits 2 with
`other_session`.

**R4a. A launch `interactive` starts a launch lease.** When koto records a
launch value of `interactive`, it also takes a launch lease on the person's
behalf, with the launch label as holder, starting at the earlier of the launch
time and koto's clock, and expiring 900 seconds after that start. It stands in
for a person who may be on the way, not for evidence that anyone is there:

- the session reads interactive, because `lease`, from the first read on;
- nothing renews it: a person's activity (R6) or a program lease carries the
  session past it only by deciding R8 themselves;
- it ends when it expires, or earlier when an agent sets its own session
  `auto` (R2), which is how an agent switches its session to auto at any time
  and has that accepted and recorded as its own change;
- a launch time so old that its lease has already expired when koto records
  it records the lease as ended by expiry at once, with `ended_at` its expiry
  time.

The launch mode is never a hand-set mode, so it never holds a session
interactive past its launch lease on its own.

**R5. A program lease.** A program outside an agent session takes or renews a
lease on a session by runner id, naming itself as holder (R1's label grammar)
and a period from 15 to 900 seconds, 120 when it gives none. The lease expires
at koto's clock time of the take or renewal plus the period. A take by a
holder that already holds a lease is a renewal and replaces its expiry,
whether or not the old one had expired. The holder ends its lease at once by
releasing it; releasing a holder that holds no live lease changes nothing and
exits 0. Leases are written to the asked runner id's anchor. A program lease never
touches a launch lease: a take, renewal or release under the launch label's
name acts only on a program lease of that name. An anchor keeps
at most 16 live holders: a take that would make a seventeenth exits 2 with
`invalid_value`, and expired leases don't count. A lease taken, renewed or
released inside an agent session exits 2 with `other_session`. Nothing needs
to run for a lease to end: expiry is checked when the session is read.

**R5a. Nothing inside the session extends presence.** A lease lapses on
koto's clock alone. No command run inside an agent session can take, renew or
release a lease, report activity, supply a launch value or a caller's record
(R4 to R7), or set a mode as `person` without a person's turn (R3), so nothing
the agent does keeps its own session interactive. The one presence change an
agent can make is to end its session's launch lease by setting itself `auto`.

**R6. Reported activity.** A caller outside an agent session reports that a
person was active in a session at a time, with a label. koto keeps, on the
asked runner id's anchor, the latest time reported with its label: a newer
report replaces it, and a report older than the one held, or more than 60
seconds ahead of koto's clock, is ignored and exits 0. Inside an agent session
a report exits 2 with `other_session`. koto does not read activity from a
transcript itself: a prompt a program delivered on a runner's command line is
labelled exactly like a person's typing, and only the program that delivered
it can tell the two apart.

**R7. A caller's own record on a read.** A read may carry the caller's own
record of the session's mode (mode, origin, setter, label and time) and its
latest activity time with a label, validated as R2a says. koto applies them to
the asked runner id's anchor before it answers: a `launch` record as R4 (and
R4a) would, activity as R6 would, and a `hand` record is recorded when the chain holds no record, and replaces
the chain's record when its time is strictly later than the chain's record's time and no
more than 60 seconds ahead of koto's clock, keeping the caller's time, so a
mode the owner set by hand through another tool reaches koto on the next read.
A caller's `hand` record of `auto` by `agent` ends a live launch lease as R2
does. A read carrying caller values inside an agent session exits 2 with
`other_session`. When koto holds no anchor for the runner id, it records
nothing and answers from the caller's values alone, under R8, counting the
launch lease R4a would take for a caller's launch `interactive` and no other
lease, with `anchored` false and `source` `caller`.

**R8. Interactive now.** A read answers, for one runner id, whether the
session is interactive now, taking the first of these that holds:

1. the record is origin `hand` with setter `person`: its mode, because `hand`;
2. a lease on the chain is live: interactive, because `lease`;
3. the latest activity is recent, under the read's window (1 to 86,400
   seconds, 900 when the reader gives none): interactive, because `activity`;
4. there is any other record (origin `launch`, or an agent's `auto`): not
   interactive, because `record`;
5. there is no record: interactive, because `no-record`.

So a mode a person set by hand decides first, in either direction, and no
lease, activity or agent's switch overrides it until a person changes it; the
read then prints the agent's switch beside the person's record, so it says
why the session still reads as the person set it. An agent's `auto` ends the
launch lease, which only stood in for a person who might come, but doesn't
outrank evidence that a person is there: a live program lease or recent
activity keeps the session interactive, and the read names which. A launch
`interactive` holds through its launch lease and then reads not interactive:
the mode a session was launched in counts as a record, never as the owner's
choice.

**R9. The read's output.** The read prints one JSON object with these members,
whatever decided: `v` (`1`), `runner_id`, `anchored`, `source` (`koto`, or
`caller` under R7's no-anchor case), `read_at` (koto's clock at the read, in
R1's time format), `interactive` (`true` or `false`), `because` (`hand`,
`lease`, `activity`, `record` or `no-record`), `record` (the R1 fields, or
null), `leases` (every live lease on the chain, each with `holder`, `kind`
(`launch` or `program`) and `expires_at`, ordered by expiry, earliest first,
then holder), `ended` (the lease on the chain that ended most recently other
than by release, with `holder`, `kind`, `ended_at` and `how`, which is
`expired` or `agent_auto`; or null; only the most recent end is kept, since
a reader needs it to tell the current state's cause), `agent_switch` (an
agent's `auto` recorded beside a person's `hand` record under R2, with
`label` and `set_at`, or null), and `activity` (`at` and `label`, or
null). A reader tells a session nobody came to (`because` `record`, `ended`
with `how` `expired`, and no `activity` after the lease began) from one an
agent switched (`how` `agent_auto`) and from one a person switched (`because`
`hand`). A reader ignores members it doesn't know: a later feature may add
members to this object, so one read can carry both this answer and what that
feature records about the session. A session a person set `interactive` and
its agent then switched reads `because` `hand` with `agent_switch` set, which
a reader renders as "set interactive by hand by a person; agent's switch to
auto recorded at T".

**R10. The record follows the session.** A read under a runner id walks its
chain from that anchor back. It takes the record and the activity each from
the nearest anchor that holds one, the live leases from every anchor in the
chain, and the ended lease with the latest `ended_at` on the chain. Every
write (a set, a launch value, a lease, an activity report, a caller's values)
under an id writes only that id's anchor, except that an agent's `auto` ends a
launch lease on whichever anchor of the chain holds it. A walk stops at 256
anchors; a longer chain exits 3 with `store_unreadable`.

**R11. Reads change nothing they don't name.** A read writes only what R7
lets a caller's values write. A read with no caller values writes nothing.

**R12. koto never names a watcher.** Setting, leasing, reporting and reading
all work with no watcher present, and no koto command name, help text, output
or error message names a watcher tool. The one existing mention, in the help
for `koto session anchor correct`, is removed.

**R13. A watcher's configured command.** A workspace connects a watcher's
`mode` question to koto with a command it owns, which runs one koto read per
question and maps the answer: `interactive` true to the watcher's
`interactive`, false to `auto`, with `because` passed on as the answer's basis
and, as its holder, the holder of the live lease expiring last when `because`
is `lease`, or of the ended lease when `because` is `record` and `ended` is
set. The command passes the watcher's own record and activity as R7's caller
values. When koto isn't installed, the command answers from the watcher's own
record. When koto is installed and its read exits non-zero, the command exits
non-zero. No koto code knows the command exists.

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
   for each session it watches in each pass of its checks, records the last
   answer, and its view of a session shows that answer, its basis and holder,
   and the command as source.
4. A `mode` command that exits non-zero, prints an answer the watcher can't
   parse, or runs past the watcher's existing answer timeout leaves the
   session alone, records "can't tell" naming the session, leaves its dialog
   standing and keeps its unit.
5. A basis of `no-record` reads interactive for dialogs but is not, on its own,
   a reason to keep a unit; a live lease keeps a unit, and a lapsed one is no
   reason to keep it on its own. Every other basis goes through the watcher's
   existing keep rules for the mode answered.
6. The watcher's facts for a session tell a lapse from a switch: while a
   launch lease holds they read interactive with the lease and the time it
   lapses; after it expires with no activity since, they read auto with the
   lease named and the time it lapsed with nobody arriving; after an agent's
   `auto` they read auto as the agent's switch; after a person's set they read
   the mode as set by hand, naming an agent's later switch when there is one.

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
`mode` request with origin `launch` and the dispatch's time. A session
dispatched `interactive` therefore reads interactive straight away, because
`lease`, with the dispatcher's label as holder (R4a), before anyone types in
it. A person who arrives keeps it interactive by typing (activity) or through
a program lease; one who sets it by hand fixes it until changed; an agent that
switches itself to `auto` ends the launch lease and reads auto unless a
person's activity or a program lease says someone is there. If nobody arrives
within 900 seconds, it reads auto, because `record`. With no `mode` command
configured the watcher keeps reading its own dispatch-time record as it does
today.

### Non-functional

**R15. Read time.** On a host whose koto store holds 5,000 sessions, a read of
one session opens only the anchors in that session's chain, and finishes in
under two seconds on the Linux CI runner koto's benches run on.

**R16. No stale answers.** koto caches nothing between invocations: a set,
lease, release or report by one invocation is what the next read sees.

**R17. Fail safe.** A read that can't decide (an anchor it can't read, a
record it can't parse, a chain longer than 256, or, for a read carrying caller
values, a lock it can't take within five seconds) exits 3 with
`store_unreadable` and prints no answer object.

## Acceptance Criteria

koto's criteria run as koto's own tests, with no watcher installed, and inject
the clock wherever a criterion compares times. A test that needs a write to
fail injects the failure rather than relying on file permissions. The
watcher's criteria (the last group) run in the watcher's own functional tests,
with a stub runner and a workspace whose configured `mode` command calls koto.
A race criterion runs its pair of calls behind a barrier 100 times and passes
only if every run holds.

Setting and reading:

- [ ] A test sets a session `interactive` as `person` with label `test:cli`
  from outside any agent session at T1, and the read prints `"v": 1`,
  `runner_id`, `anchored` true, `source` `koto`, `read_at` equal to the
  injected clock, `interactive` true, `because` `hand`, and a record with
  `interactive`, `hand`, `person`, `test:cli` and T1 with its milliseconds,
  and `leases` empty, `ended` null and `activity` null.
- [ ] Setting `auto` as `agent` at T2 then reads `interactive` false, `because`
  `record`, with a record of `auto`, `hand`, `agent`, T2; setting `auto` as
  `person` at T3 reads `because` `hand`.
- [ ] Sets with mode `manual`, setter `robot`, setter `agent` with mode
  `interactive`, an empty label, a 65-character label and a label holding a
  space each exit 2 with `invalid_value`; a set for a runner id with no anchor
  exits 2 with `no_anchor`; a set whose write is made to fail exits 3 with
  `store_unreadable`; none changes what a read prints.
- [ ] Each error prints one JSON object whose code is the one named.
- [ ] A set, a lease take, a release and an activity report by one process are
  each what a read in a new process started straight after it prints.

Who may write, inside an agent session:

- [ ] A set of `interactive` as `person` on the session's own chain succeeds
  when its transcript's latest user turn is a person's, and exits 2 with
  `person_turn_required`, changing nothing, when that turn is a task
  notification, a message from another session, a self-wake or carries a label
  koto doesn't know, or the transcript is missing, unreadable, 8 MiB plus one
  byte, or not in the runner's format.
- [ ] A set of `auto` as `agent` on its own chain succeeds in every one of
  those cases.
- [ ] A set on another session's chain exits 2 with `other_session`; with
  `CLAUDE_CODE_SESSION_ID` and `KOTO_ANCHOR` naming different ids, every write
  exits 2 with `other_session`; with only `KOTO_ANCHOR` set, its id is the
  session's own.
- [ ] A transcript whose message text holds a sentinel string is read for the
  check, and the sentinel appears in no output, error or file koto writes.
- [ ] A launch value, an activity report, a lease take, renewal and release,
  and a read carrying caller values, each run inside an agent session, exit 2
  with `other_session` and record nothing.
- [ ] With a program lease taken from outside, every write above attempted
  from inside before its expiry, and agent turns simulated with no person's
  turn, the lease still lapses at its expiry.

Launch values and the launch lease:

- [ ] On an anchored session with no record, a launch value `auto`, `person`,
  T1 is recorded with origin `launch`, and the read prints `interactive` false,
  `because` `record`; a later launch value `interactive` changes nothing and
  exits 0; two racing first launch values leave one recorded and both reads
  agreeing.
- [ ] A launch value on an anchor whose predecessor in the chain holds a
  record changes nothing.
- [ ] A launch value `interactive` with label `dispatch` at T, with the clock at
  T, reads `interactive` true, `because` `lease`, a lease with holder
  `dispatch`, kind `launch`, expiry T plus 900 seconds; at T plus 899.999 it is
  still live; at T plus 900 it reads `interactive` false, `because` `record`,
  `leases` empty, and `ended` with `dispatch`, `launch`, T plus 900 and
  `expired`.
- [ ] A launch value `interactive` dated T minus 300 expires at T plus 600; one
  dated T plus 30 starts at T and expires at T plus 900; one dated T minus 1000
  reads `because` `record` at once with `ended` `expired`.
- [ ] After a launch `interactive` at T, an activity report at T plus 600 keeps
  it interactive at T plus 901, `because` `activity`.
- [ ] An agent switching its own session to auto: after a launch `interactive`
  at T, a set of `auto` as `agent` at T plus 60 succeeds, reads `interactive`
  false, `because` `record`, a record of `auto`, `hand`, `agent`, T plus 60,
  `leases` empty, and `ended` with `dispatch`, `launch`, T plus 60 and
  `agent_auto`; a person's activity reported at T plus 120 then reads
  interactive, `because` `activity`.
- [ ] A person actually there outranks the agent's switch: with a launch lease
  and a program lease `window:test` live, a set of `auto` as `agent` ends the
  launch lease only and reads `interactive` true, `because` `lease`, `leases`
  holding `window:test`; with recent activity instead of the program lease, it
  reads `interactive` true, `because` `activity`.
- [ ] A person's hand-set mode decides first: a launch `interactive` at T
  followed at T plus 5 by a set of `interactive` as `person` reads `because`
  `hand` at T plus 901 and after a program lease is taken and lapses; a set of
  `auto` as `person` reads `interactive` false, `because` `hand`, while a
  program lease is live and while activity is recent.
- [ ] A session set `interactive` as `person` after its launch lease expired
  reads `because` `hand` until a person's later set changes it.
- A person's hand-set `interactive` outlasts the agent's switch: after a set of
  `interactive` as `person` at T, a set of `auto` as `agent` at T plus 60 is
  accepted (exit 0) and the read prints `interactive` true, `because` `hand`,
  the person's record unchanged, and `agent_switch` with the agent's label and
  T plus 60; a set of `auto` as `person` at T plus 120 then reads `interactive`
  false, `because` `hand`, with `agent_switch` null.
- With no person's record, an agent's `auto` over a launch record becomes the
  record (`auto`, `hand`, `agent`) with `agent_switch` null.

Caller values on a read:

- [ ] A read carrying a caller's `hand` record on an anchored session with no
  record records it with the caller's time.
- [ ] A read carrying a caller's `hand` record later than the chain's record
  replaces it with the caller's time; one earlier or equal is ignored; one more
  than 60 seconds ahead of the clock is ignored; a caller's `launch`
  `interactive` on a session with no record takes the launch lease as R4a; a
  caller's `launch` record is ignored once a record exists; a caller's `hand`
  `auto` by `agent` ends a live launch lease.
- [ ] A caller record with an invalid field exits 2 with `invalid_value` and
  records nothing.
- [ ] For a runner id with no anchor, a read carrying a caller's record
  `interactive`, `hand`, `person` prints `anchored` false, `source` `caller`,
  `interactive` true, `because` `hand`, and a following read with no caller
  values prints `because` `no-record`.
- [ ] For a runner id with no anchor, a read carrying a caller's `launch`
  `interactive` dated T reads `interactive` true, `because` `lease`, until T
  plus 900 and `because` `record` after.
- [ ] A read with no caller values leaves the store byte-for-byte as it was.

Program leases:

- [ ] A stand-in program takes a lease with holder `window:test` and period
  30 on an `auto` session at T; the read prints `interactive` true, `because`
  `lease`, and the holder, kind `program` and expiry T plus 30. At T plus 30
  with nothing else run, the read prints `interactive` false, `because`
  `record`, `leases` empty, and `ended` with `window:test` and `expired`.
- [ ] A take with no period expires 120 seconds later; renewing before expiry
  moves the expiry; a take by the same holder after expiry is accepted as a
  renewal; releasing makes the next read not interactive at once and leaves
  `ended` as it was; releasing a holder with no live lease exits 0 and changes
  nothing.
- [ ] Two holders with expiries T plus 60 and T plus 30 print in `leases`
  ordered T plus 30 first; once the first expires, `ended` names it, and once
  the second expires, `ended` names the second.
- [ ] A period of 14, 901 or 30.5 exits 2 with `invalid_value`; a seventeenth
  live holder exits 2 with `invalid_value`; with sixteen holders of which one
  has expired, a new take succeeds.
- [ ] A take, a renewal and a release racing on one anchor, and two takes by
  different holders racing at sixteen live holders, each leave a state some
  order of the calls would leave: never seventeen live holders, never a lost
  renewal.
- [ ] A lease take, a release, an activity report and a launch value for a
  runner id with no anchor each exit 2 with `no_anchor`.
- [ ] With a launch lease held by `dispatch`, a program take, renewal and
  release under holder `dispatch` leave the launch lease as it was.

Activity:

- [ ] On an `auto` session, an activity report at T with label `watcher` reads
  interactive, `because` `activity`, with `at` T and label `watcher`, at T plus
  899.999 and not at T plus 900 with the default window; with a window of 60 it
  reads not interactive at T plus 60; windows of 0, 86,401 and 1.5 exit 2 with
  `invalid_value`.
- [ ] A newer report replaces the held one with its label; a report older than
  the held one, or more than 60 seconds ahead of the clock, leaves it
  unchanged and exits 0.

No record:

- [ ] An anchored session with no record, no lease and no activity reads
  `interactive` true, `because` `no-record`, `record` null, and exits 0.

Chain, host and failures:

- [ ] A mode set under id A reads under B after a resume from A to B, and
  under C after a further cleared context from B to C; with records under A and
  B, C reads B's; with activity under A only, C reads A's; leases live under A
  and under C both print when reading C; a set under C reads under C, and A
  still reads its own record.
- [ ] An agent's `auto` under C ends a launch lease held under A.
- [ ] A chain of 256 anchors reads; one of 257 exits 3 with `store_unreadable`
  and prints no answer object.
- [ ] After a set, a lease take, a launch value and an activity report, an
  export of the session to a bucket holds none of them, and importing a bucket
  copy that carries a mode file for the same anchor leaves the host's mode,
  leases and activity as they were.
- [ ] A read carrying caller values while another process holds the anchor's
  lock for six seconds exits 3 with `store_unreadable` and prints no answer
  object.
- [ ] For a read, a run with an anchor made unreadable, and one with its record
  truncated mid-object, exits 3 with `store_unreadable` and prints no answer
  object; a write while another process holds the anchor's lock for six
  seconds exits 3 with `store_unreadable`.
- [ ] A bench on a store seeded with 5,000 sessions reads one session, and a
  counter of anchors opened sees only the asked session's chain; the counter
  is the primary check, and the read must also finish in under two seconds on
  the CI runner.
- [ ] A reader built from the R9 member list parses an answer that carries an
  extra member and gives the same `interactive` and `because`.
- [ ] A test walks `koto --help` and every subcommand's help, runs every
  command above including each refusal, and finds no occurrence of "niwa",
  case-insensitively, in any of it, including the help for
  `koto session anchor correct`. "niwa" is the one watcher tool this check
  knows; a new one joins its list.

The watcher's criteria (pass only once the R14 changes land on the watcher's
side):

- [ ] With a stand-in program holding a lease on a session the watcher
  records as dispatched `auto`, the watcher's next pass shows the session
  interactive with basis `lease` and the program as holder, and leaves its
  dialog standing; once the program stops renewing and the period passes, a
  later pass shows it auto with no command run by anyone.
- [ ] A session a person typed in, with no program running, shows interactive
  in the watcher's view with basis `activity`, as koto's read does with the
  watcher's activity passed in.
- [ ] A session with no recorded mode shows interactive with basis
  `no-record`, its dialog is left standing, and its finished unit is not kept
  for that reason alone; a finished unit with a live program lease is kept,
  and one whose lease has lapsed is not kept for that reason.
- [ ] With `koto` removed from the command's path, the watcher's view and
  decisions follow the watcher's own record, and nothing logs an error.
- [ ] With koto installed and its read made to exit non-zero, and separately
  made to hang past the answer timeout, a session standing on a dialog is left
  standing, its unit is kept, and the watcher's record says it can't tell,
  naming the session.
- [ ] With no `mode` command configured, the watcher's decisions on the same
  sessions are the same as before this change.
- [ ] Each pass asks the command once per watched session, and the view shows
  the last answer with its basis, holder and the command as source; with two
  program leases live, the holder shown is the one expiring last.
- [ ] A `mode` command that prints an answer the watcher can't parse is
  treated as can't tell, as a failing one is.
- [ ] The dispatch lease: a session dispatched `interactive` shows interactive
  at once, before anyone types in it, with its facts reading the dispatch
  lease and the time it lapses, and its dialog is left standing; with the
  test clock moved past 900 seconds and nobody typing, they read auto with the
  dispatch lease lapsed at that time with nobody arriving.
- [ ] A switch is told from a lapse: in a session dispatched `interactive`, an
  agent's own `auto` is accepted, recorded as the agent's change, and its
  facts read auto as the agent's switch, not as a lapse; a person's set reads
  as set by hand.
- [ ] In a session a person set `interactive` by hand, the agent's switch to
  `auto` is accepted and recorded as the agent's change, and the watcher's
  facts read interactive, set by hand by a person, with the agent's switch to
  auto and its time named.
- [ ] A hand-set mode stays until changed: a session dispatched `interactive`
  and set `interactive` by hand right after, and another set so after its
  dispatch lease lapsed, both show interactive, basis `hand`, past the launch
  period and with a lease taken and lapsed, until set otherwise.
- [ ] Nothing the agent does extends the dispatch lease: in a session
  dispatched `interactive`, the agent's own turns and tool calls, with no
  person typing, leave it lapsing at its original time.
- [ ] A program's own prompts aren't activity: a session receives a dispatch's
  first prompt, a retask and a wake from the watcher, with no person typing;
  every `mode` request for it in the next passes carries no activity at or
  after those deliveries, and once its dispatch lease is over koto's read is
  `because` `record`. A person's typed turn after them is carried as activity
  and reads `because` `activity`.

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
- koto tells inside from outside an agent session by the session's
  environment. An agent running as the same user that strips those variables,
  or starts a detached process, is treated as a program at the shell, and can
  also write koto's files directly. The refusals stop an agent using koto as
  documented; they don't stop a hostile process acting as the owner.
- A caller's activity report is trusted the same way. A watcher that counts
  its own delivered prompts as a person's activity will hold sessions it
  should get moving; telling the two apart stays the watcher's job.
- A launch `interactive` reads not interactive once its launch lease, any
  other lease and recent activity have all lapsed. A launcher that wants a
  session to stay interactive regardless has to set it by hand, which records
  the choice as a person's.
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
own if nobody comes. The 900 seconds cover a person walking to a session they
just dispatched (switching to its window, finding it, reading what it has
done) with room to spare, and match the longest period any program may hold
(R5), so no session stays exempt longer than fifteen minutes with nobody in
it. A watcher can set its own patience windows against that number.

**An agent's `auto` ends the launch lease but not a person's presence.** A
watcher's rule already lets an agent switch its own session to `auto` at any
time and records that as the agent's change; this PRD keeps that rule as
written. The launch lease only stands in for a person who may be coming, so
the agent's switch ends it. A program lease or recent activity is evidence a
person is actually there, so it outranks the agent's switch, and the read
says which.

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
