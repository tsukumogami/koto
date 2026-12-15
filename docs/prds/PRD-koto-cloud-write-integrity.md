---
schema: prd/v1
status: In Progress
problem: |
  On the cloud backend a koto write can miss the bucket and still exit 0. With
  the bucket unreachable, koto keeps the write on this host and warns on stderr.
  With the cloud settings missing, koto resolves the local store and appends to
  the cloud session's local copy with no message at all. The scripts and agents
  that drive koto read stdout and the exit code, so they can't tell either case
  from a write that synced, and a run's record can be lost without any signal.
goals: |
  Exit 0 from a writing command means the write is in the store the session
  belongs to. A write that didn't reach that store ends in a non-zero exit and a
  stable code on stdout that says what was kept on this host and how to push it.
  A write aimed at a store other than the session's own is refused before it
  lands. Working without the bucket stays possible, but only when asked for.
motivating_context: |
  koto#671 and koto#672 reported the two shapes. An exploration on 2026-12-14
  read every write path of the cloud backend at v0.50.0 and reproduced both by
  hand, including one run where the last transition of a cloud session was
  written locally by a process without cloud settings and then cleaned up, so
  the end of the run existed nowhere.
absorbed:
  - docs/briefs/BRIEF-koto-cloud-write-integrity.md
---

# PRD: Cloud write integrity

## Status

In Progress

Absorbed [BRIEF-koto-cloud-write-integrity](docs/briefs/BRIEF-koto-cloud-write-integrity.md); carried in Absorbed Brief.

## Absorbed Brief

The feature was framed around one question a caller of koto can't answer
today: after a writing command exits 0 on the cloud backend, is the write in
the bucket? The framing found two ways the answer is no without any signal a
script reads. The bucket can't be reached and koto keeps the write locally
behind a warning, or the process never had the cloud settings and koto writes
to the session's local copy as though it were a local session. Both come from
one deliberate policy, that this host's copy is the truth and the bucket
catches up, which suited a person at a terminal and doesn't suit the scripts,
hooks and agents that now drive koto.

The outcome it set is that exit 0 can be trusted, that a write which missed
the session's store is reported on the channel callers read and says what was
kept here, that a write aimed at the wrong store is refused before it lands,
and that "this session doesn't exist" and "the bucket couldn't be asked" never
read the same. Five journeys carried it: an agent ticking during an outage, a
hook with a trimmed environment, a coordinator reading a worker's session, a
person choosing to work offline, and an agent starting a session while the
bucket is down. They are the User Stories below, with a sixth for removal.

The boundary it drew holds every default writing command, the store check,
the ways a process lands on the wrong store unasked, the version record,
existence checks that feed a write, removal order, a pull onto a fresh host,
stable codes, and the callers in sibling repositories that would otherwise
break or stay blind. It left out the name index's operator experience,
sessions that land under another directory's prefix, the request cost of a
tick, a minimum koto version in the bucket, any change to sessions that never
belonged to a bucket, and making a local and a bucket write atomic. Those are
the Out of Scope list below. The framing drew on koto#671, koto#672, koto#691,
koto#657, koto#667, koto#647, koto#473, koto#370 and koto#378, on the shipped
rule in `docs/designs/current/DESIGN-cloud-missing-session-lookup.md` that a
check which can't finish is never answered as not-found, and on
`docs/designs/current/DESIGN-koto-cloud-session-config.md` and
`docs/designs/current/DESIGN-config-and-cloud-sync.md`, where bucket failures
were made non-fatal.

## Problem Statement

With `session.backend` set to `cloud`, koto treats the store under its own root
as the truth and the bucket as a copy that catches up. Each default write goes
to this host first. If the push that follows fails, koto prints a line starting
`warning: cloud sync` on stderr, leaves stdout as it would have been, and exits
0. That was chosen on purpose when the reader was a person at a terminal.

The reader is now usually a script or an agent. shirabe's scripts and niwa's
hooks check the exit code and discard stderr. Run against an endpoint that
refuses connections, koto 0.50.0 behaves as follows:

- `koto init` exits 0 with six warnings; the bucket has no session.
- `koto next --with-data` exits 0 and prints the next directive; nothing is
  pushed.
- `koto session flush`, the command meant to force a push, prints
  `{"flushed":false,...}` and exits 0.
- `koto context add` exits 3 with a JSON error. It was made strict earlier, so
  koto's own commands disagree about what a failed push means.

Repair depends on the same host running another koto command on the same
session, because the record of what is owed lives under koto's root on that
host. A worker in a short-lived checkout that exits after a failed push leaves
the bucket short for good.

A second shape needs no outage. The local store and the cloud backend's local
copy are one directory, and the backend is chosen once per process from
configuration, never from the session. A process that lacks the cloud settings
resolves the local backend, finds the session, and appends: no warning, exit 0.
Three ordinary situations produce such a process today: a hook run with a
trimmed environment, a child launched by a policy that strips the settings, and
a project configuration file whose `[session]` table omits the backend and so
resets it to local. A cloud session ticked to its last state this way was then
cleaned up locally while the bucket kept a copy that stops short of the end:
no store held the run's last state. The session's
header records the bucket it belongs to; only `koto init` reads that record.

Three smaller defects sit on the same paths. An existence check that fails is
read as "absent", so `koto init` during an outage creates a session whose name
the bucket may already hold. The session's version record is updated without a
lock and marked synced before the bucket confirms it, so one host can conflict
with itself and a failed push can look finished. And removal runs local-first:
the copy on this host can be deleted before anyone has confirmed what the
bucket holds.

## Goals

1. A caller can trust exit 0 from a writing command without reading stderr or
   running a second command: either every required object of the write is
   confirmed in the session's bucket, or the caller asked on that command to
   work without the bucket and the output says the write is owed.
2. A write that didn't reach the session's store is reported on stdout and in
   the exit code, in a form a script can branch on, and says whether the
   write was applied on this host.
3. A process that resolved the wrong store can't append to a cloud session by
   accident.
4. "Couldn't ask the bucket" and "the bucket says no" read differently on every
   path that leads to a write or a removal.
5. Offline work is still possible, as an explicit choice that leaves a trace.
6. A tick that succeeds costs no more requests than it does today.

## User Stories

**An agent ticking a workflow during a bucket outage.** As a skill's loop
running `koto next` with evidence, I want a failed push to stop me with a
reason, so that another host never resumes from a state older than the one I
acted on. The response tells me the write was applied here, names the state
the session reached, and says the push is owed. When the bucket is back I run
`koto session flush`, then `koto next` with no evidence, and continue from the
directive it returns.

**A hook that runs with a trimmed environment.** As the owner of a workspace
hook that closes a session's anchor when its checkout is reclaimed, I want the
hook to fail when it can't reach the session's bucket, so that I find out the
hook lacks the backend settings instead of leaving the bucket's copy open.

**A coordinator reading what a worker did.** As a coordinator on another host,
I want every state the bucket shows for a worker's session to be one the
worker's command reported success for, so that a worker whose pushes failed
reads as stopped at its last confirmed state and not as idle.

**A person working offline on purpose.** As a developer without a connection,
I want to keep ticking a cloud session by asking for it on the command, so that
my writes are kept locally, marked owed in the output, and pushed by the next
writing command or flush that reaches the bucket.

**An agent starting a session while the bucket is down.** As a skill running
`koto init`, I want to be told the name couldn't be checked, so that I don't
create a second session under a name the bucket already holds.

**A script that removes finished sessions.** As a cleanup script, I want
removal to fail when the bucket's side can't be confirmed, so that the only
remaining copy of a run is never the one I just deleted.

## Requirements

Terms used below. A **cloud session** is a session whose own record names a
bucket as its store. A **writing command** is any koto command that appends to
a session's log, changes its context, changes its metadata, or removes it. The
**required objects** of a session are the ones a second host needs to attach
and continue: its state log, its template, its context content and manifest,
and its version record. The **optional objects** are everything else koto
keeps in the bucket for a session: its summary, name-index entries, pointers
and pins. **Owed** means written on this host and not yet confirmed in the
bucket. **Exit 3** is the exit status `koto context add` already returns for
an upload it couldn't confirm.

Every error object these requirements introduce is JSON on stdout and carries
a stable `code` and a boolean saying whether the command's write was applied
on this host. "Applied" means the same for every command: after the command,
this host's copy of the session includes the command's change.

### Functional: the wrong store

**R1.** Before a writing command changes a cloud session, koto compares the
store the process resolved with the store the session's record names. If the
process resolved the local backend, or a cloud backend pointing at a different
bucket, the command changes nothing on this host or in any bucket, exits 3,
and prints an error object whose `code` identifies a store mismatch, whose
applied flag is false, and whose fields name both stores.

**R2.** R1 holds whatever made the process resolve the other store: settings
absent from the environment, a configuration file that names another backend,
or an option that forces a local root.

**R3.** R1 can be overridden for one invocation by an explicit option. An
overridden write is recorded in the session's log as an override, and the
command's output reports the override and that the write is owed. With no
such option on the command, no configuration file, environment variable or
default produces the override. An overridden command makes no request to any
bucket.

**R4.** Read-only commands are not refused under R1 and write nothing. When
`koto status` serves a cloud session from a process that resolved another
store, its JSON output says that the answer comes from the local copy only.
Read-only commands whose stdout is the stored content itself or a bare list
keep that output unchanged.

**R5.** A project configuration file that sets session options without naming a
backend leaves the backend as the other configuration sources resolved it.

**R6.** With the cloud backend selected and no bucket configured, every command
that would use the backend, reading or writing, exits 3 with a configuration
error naming the missing setting, the applied flag false, and makes no
request. This holds whatever session the command names, cloud or not. koto never substitutes
a default bucket name. Other incomplete settings are not covered here: an
endpoint is optional, and missing or wrong credentials surface as rejected
requests under R12.

### Functional: the right store, unavailable

**R7.** When a writing command on a cloud session applies its write on this
host but can't confirm every required object in the bucket, it exits 3 and
prints an error object with the push-owed `code`, the applied flag true, a
`reason`, the state the session is in on this host, the exact list of required
objects that are owed, and the command that pushes them. The `reason` is one
of two values: the bucket couldn't be reached, or the bucket rejected the
credentials. The push-owed `code` is the same for both. The version record is
owed whenever any other required object is owed, because it describes them.
This holds for every writing command, for whichever required objects that
command writes: starting a session, ticking with evidence, rewinding,
cancelling, recording a decision or an override, adding and removing context,
and any other command that appends to the session's log.

**R8.** After R7 the caller resubmits nothing. Once the owed writes are pushed,
`koto next` with no evidence returns the directive for the state the failed
command reached. koto doesn't detect a caller that submits the same evidence a
second time: that evidence is treated as new evidence for the state the
session is now in. The applied flag and the state in R7's object are what a
caller uses to avoid it.

**R9.** What is owed is recorded on this host so that it survives the process.
Every later writing command on that session pushes the owed required objects
before applying its own write. If it can't, it applies nothing, exits 3 with
the applied flag false, and lists what is owed; the `code` is push-owed with
its `reason`, or the conflict `code` of R12 when another host wrote first.
Read-only commands never push.

**R10.** `koto session flush` pushes everything owed for the session, required
and optional. It exits 0 only when nothing is owed after it runs. Otherwise it
exits 3 with the push-owed `code` and lists what remains.

**R11.** `koto status` on a session with owed writes exits 0 and lists them in
its JSON output, required and optional.

**R12.** A push that the bucket rejects because another host wrote first is
reported with a conflict `code` of its own, not the push-owed `code`, because
the caller's next step differs: `koto session resolve`, not a flush. The
object carries the applied flag and the owed list as in R7.

**R13.** A writing command accepts an explicit per-invocation option to work
without the bucket. With it, the command makes no request to the bucket even
when the bucket is reachable, applies its write on this host, exits 0, and its
output says the write is local and lists what is owed. The log records that
the write was made offline. The option is accepted by every writing command,
including the one that starts a session, where it also skips the existence
check of R20. The exceptions are the commands that remove a session and those
whose whole job is to push or reconcile (`koto session flush`,
`koto session resolve`). A removal has nothing to keep
owed, so a removal command given the offline option or the override of R3 is
refused as a usage error and removes nothing. With no such option on the
command, no configuration file, environment variable or default produces this
behaviour.

**R14.** The offline option of R13 and the override of R3 are separate. The
offline option doesn't lift R1: a process that resolved another store is still
refused unless the override is given. The override implies that the write
stays on this host, so an overridden write needs no offline option.

**R15.** Optional objects may stay owed without failing a command. A command
whose required objects are all confirmed exits 0 even when an optional object
is owed. Owed optional objects are listed by R10 and R11, pushed by
`koto session flush`, and attempted, without affecting the exit status, by
later writing commands.

### Functional: the version record

**R16.** A failed write of the version record is a failed push under R7.

**R17.** This host's copy of the version record is marked as synced only after
the bucket has confirmed the objects that version describes.

**R18.** Two koto commands running at once on one host against one session
never produce a version conflict with each other.

**R19.** When koto can't read the bucket's version record, it treats the
bucket's version as unknown, not as absent. A writing command in that
situation applies its write on this host, sends no write to the bucket, and
fails under R7 with the reason that the bucket couldn't be reached.

### Functional: checks and removal

**R20.** An existence check that can't finish is never read as "absent" by a
command that creates a session. `koto init` and `koto session start` in that
situation create nothing on this host, exit 3, and reply with the error koto's
session lookups already use for a check that couldn't finish, including its
reason, with the applied flag false.

**R21.** koto removes this host's copy of a cloud session only after the
bucket's side is confirmed. What each command does to the bucket's copy is
unchanged from v0.50.0: the cleanup a last tick performs, `koto session
cleanup` and `koto session prune` all delete it. Confirmed means two things
in order: nothing required is owed for the session, so the bucket held the
whole record before it was removed, and the bucket's delete then succeeded.
If koto can't confirm, the local copy stays. `koto session cleanup` and
`koto session prune` then exit 3 with a `code` of their own for a removal
the bucket didn't confirm. A last tick whose push was confirmed and whose
delete failed exits 0, because its write is safe, and its output says the
session was kept and why.

**R22.** `koto session prune` run in one workspace removes only local copies
that sit under that workspace and only the bucket objects those copies'
records name. A session imported into a second workspace on the same host
keeps its local copy there and the bucket objects its record names.

**R23.** Pulling a cloud session onto a host that has no directory for it
succeeds, creating what it needs.

**R24.** `koto session resolve` and `koto session rebind` exit 3 when any
object they had to fetch or write failed, and name the objects.

### Functional: codes and exit status

**R25.** Each `code` introduced here is listed in koto's error code reference
with a sentence on what it means and a sentence on what the caller does next.

**R26.** Every refusal and failure introduced here exits 3, except the usage
error of R13, which exits as koto's other usage errors do.

**R27.** With stderr discarded, a caller can tell apart, from stdout and the
exit status, these six cases: store mismatch, missing bucket setting, push
owed because the bucket couldn't be reached, push owed because credentials
were rejected, conflict with another host, and a check that couldn't finish.
Four are separate `code` values; the two push-owed cases share a `code` and
differ in `reason`.

### Functional: callers

**R28.** The two workspace hooks that run koto, the one fired when a checkout
is reclaimed and the one fired before an instance is removed, receive the
session backend settings of the workspace, so they resolve the session's
bucket.

**R29.** shirabe's launch policy and its test guard follow one rule: a child
process either receives the parent's session backend settings unchanged, or
runs with a koto home of its own. A child that shares the parent's koto home
without the parent's backend settings is not launched.

**R30.** The two shirabe call sites that decide by matching koto's message text
branch on the `code` instead.

**R31.** koto's three skills (koto-user, koto-author, koto-adhoc) name each new
`code`, both explicit options, and the recovery sequence of flushing and then
running `koto next` with no evidence.

**R32.** The changes for R28, R29 and R30 are merged in their repositories
before the koto release that enforces R1 and R7 is tagged.

### Non-functional

**R33.** A tick that succeeds makes no more requests to the bucket than it does
at v0.50.0.

**R34.** A failing writing command adds no retries of its own: it makes at most
as many bucket requests as the same command makes when it succeeds, plus the
one retry per request the client library already performs.

**R35.** Sessions whose record names no bucket behave exactly as they do at
v0.50.0 on every command: same stdout, same exit status. The one exception
is a process that selected the cloud backend with no bucket, which R6 fails.

**R36.** The tests for the criteria below that use the in-process bucket are in
koto's default test target, behind no feature flag, so the test job required
on every pull request runs them.

## Acceptance Criteria

Unless it says otherwise, a criterion runs in koto's test suite against the
in-process test bucket, and "fails" means exit 3 with the named `code` in the
JSON on stdout. Criteria assert on stdout, the exit status, and the state of
the local copy and the bucket afterwards; none asserts on stderr.

The wrong store:

- [ ] A cloud session is created and the cloud settings are then removed from
  the process. `koto next` with evidence fails with the store-mismatch `code`,
  the applied flag false and both store names; the session's local log is
  byte-identical before and after, and the bucket received no request.
  (R1, R2)
- [ ] The same, where the process resolved a cloud backend pointing at a
  second bucket. (R1)
- [ ] The same, where a project configuration file names the local backend.
  (R2)
- [ ] The same, where the option that forces a local root is set. (R2)
- [ ] The mismatched command with the override option exits 0; its output
  reports the override and lists the write as owed; the log holds an override
  record; no bucket received a request. (R3, R14)
- [ ] With the override named in a configuration file and in an environment
  variable but absent from the command, the mismatched command still fails
  with the store-mismatch `code`. (R3)
- [ ] The mismatched command with only the offline option fails with the
  store-mismatch `code`. (R14)
- [ ] In the mismatched process, `koto status`, `koto context get` and
  `koto context list` exit 0 and leave the session directory byte-identical;
  `koto status` marks its JSON answer as local-only, and the other two print
  what they print at v0.50.0. (R4)
- [ ] `koto session cleanup` given the offline option, and given the
  override, exits non-zero as a usage error and leaves the local copy and the
  bucket's copy in place. (R13)
- [ ] With `cloud` set at user level and a project file whose `[session]`
  table has no backend key, a new session's record names the bucket. (R5)
- [ ] With the cloud backend selected and no bucket set, `koto init`,
  `koto next` and `koto status` each fail with a configuration `code` naming
  the bucket setting and the applied flag false, and the test bucket counts
  zero requests. (R6)

The right store, unavailable:

- [ ] With every write to the bucket failing, `koto init` fails with the
  push-owed `code`, the applied flag true, the initial state, and an owed list
  naming the state log, the template and the version record. (R7)
- [ ] With the state log write failing, each of these fails with the push-owed
  `code` and the applied flag true, and the object names the state the local
  log is in, an owed list holding the state log and the version record, and a
  push command: `koto next` with evidence, `koto rewind`, `koto cancel`, a
  decision record and an override record. (R7)
- [ ] With context object writes failing, `koto context add` and
  `koto context remove` fail with the push-owed `code` and an owed list holding
  the context key, the context manifest and the version record. (R7)
- [ ] With the template write failing and every other write succeeding,
  `koto init` fails and the owed list holds the template and the version
  record and nothing else. (R7)
- [ ] After a failed tick and with the bucket restored, `koto session flush`
  exits 0, and `koto next` with no evidence returns the directive of the state
  the failed tick reached. The bucket's log equals the local log. (R8, R10)
- [ ] After a failed tick and with the bucket restored, a second `koto next`
  carrying the same evidence is evaluated against the state the first tick
  reached, not the state before it. (R8)
- [ ] After a failed tick, in a new process and with the bucket restored, a
  further `koto next` with evidence exits 0; the bucket's log equals the local
  log and holds both transitions. (R9)
- [ ] After a failed tick and with the bucket still failing, a further
  `koto next` with evidence fails with the push-owed `code` and the applied
  flag false, and the local log is unchanged by it. (R9)
- [ ] After a failed tick, `koto status` exits 0, lists the owed objects, and
  the test bucket counts no write request from it. (R9, R11)
- [ ] With the bucket still failing, `koto session flush` fails with the
  push-owed `code` and lists what remains owed. (R10)
- [ ] `koto next` with evidence against a bucket refusing connections fails
  with the push-owed `code` and the unreachable `reason`; against a bucket
  rejecting credentials, with the push-owed `code` and the credentials
  `reason`; with another host's write already in the bucket's log, with the
  conflict `code`. (R7, R12, R27)
- [ ] After a failed tick, another host advances the bucket's copy; a further
  `koto next` with evidence fails with the conflict `code` and the applied
  flag false. (R9, R12)
- [ ] With the bucket reachable, `koto next` with evidence and the offline
  option exits 0, marks the write as local, lists it as owed, records an
  offline write in the log, and the test bucket counts zero requests. (R13)
- [ ] With the offline option named in a configuration file and in an
  environment variable but absent from the command, `koto next` with evidence
  against a failing bucket fails with the push-owed `code`. (R13)
- [ ] `koto init` with the offline option and the bucket failing exits 0 and
  creates the session locally with everything owed. (R13)
- [ ] After two offline ticks, a normal `koto next` with evidence and the
  bucket reachable exits 0, and the bucket's log equals the local log. (R9,
  R13)
- [ ] After an offline tick, another host advances the bucket's copy; the next
  normal writing command on this host fails with the conflict `code`, and
  `koto session resolve` then settles it. (R12)
- [ ] With only the summary write failing, `koto next` exits 0, `koto status`
  lists the summary as owed, a following `koto next` exits 0, and
  `koto session flush` leaves nothing owed. (R15)

The version record:

- [ ] With only the version record write failing, `koto next` with evidence
  fails with the push-owed `code`, the owed list holds the version record, and
  this host's version record is not marked synced. (R16, R17)
- [ ] With a context object write failing, this host's version record is not
  marked synced. (R17)
- [ ] Twenty concurrent `koto context add` commands on one host and one
  session all exit 0; a following `koto next` exits 0; the bucket's version
  equals the local one. (R18)
- [ ] With reads of the bucket's version record failing and writes succeeding,
  `koto next` with evidence fails with the push-owed `code`, the unreachable
  `reason` and the applied flag true, and the test bucket counts no write
  request from the command. (R19)

Checks and removal:

- [ ] With listing and existence requests failing, `koto init` and
  `koto session start` each fail with the lookup-failed `code` and a reason,
  and no session directory exists afterwards. With the bucket holding the name
  and reachable, `koto init` replies as it does at v0.50.0. (R20)
- [ ] A last tick with every required object confirmed and the bucket's
  delete succeeding exits 0 and removes the local copy. A last tick with the
  state log write failing fails with the push-owed `code`, leaves the local
  copy in place, and sends no delete. A last tick with the push confirmed and
  the delete failing exits 0, reports the session as kept, and leaves the
  local copy in place. (R21)
- [ ] `koto session cleanup` with the bucket's delete succeeding exits 0 and
  removes the local copy; with the delete failing it exits 3 with the
  removal-unconfirmed `code` and leaves the local copy in place. The same pair holds for `koto session prune`, which in
  the succeeding case also removes the bucket objects the copy's record names.
  (R21, R22)
- [ ] A session is imported into a second workspace on the same host.
  `koto session prune` run in the first workspace leaves the second
  workspace's session directory and every bucket object its record names in
  place. (R22)
- [ ] On a host with no directory for a session the bucket holds, the first
  command that pulls it exits 0 and the local log equals the bucket's. (R23)
- [ ] `koto session resolve --keep remote` with one object's fetch failing
  exits 3 and names the object. `koto session rebind` with one object's write
  failing exits 3 and names the object. (R24)

Codes and exit status:

- [ ] A test collects every `code` the criteria above produce and finds each
  one in the error code reference with a non-empty meaning and a non-empty
  next step. The test that checks names in docs passes. (R25)
- [ ] Every failing case above other than the usage error asserts that the
  exit status equals 3. (R26)
- [ ] The store-mismatch, missing-bucket, push-owed, conflict,
  removal-unconfirmed and lookup-failed criteria above yield six different
  `code` values. (R21, R27)

Callers, verified in the repository that owns each:

- [ ] The workspace configuration's reclaim hook and its before-remove hook
  each list the session backend settings among the variables they receive,
  and a test in that repository runs each hook with the cloud backend
  configured and finds those settings in the hook's environment. (R28)
- [ ] A shirabe test launches a child under the launch policy with the cloud
  backend configured and finds either the parent's `KOTO_SESSION_*` variables
  unchanged in the child's environment or a koto home different from the
  parent's; the same test holds for the test guard. (R29)
- [ ] A shirabe test feeds each of the two call sites a koto error object and
  finds that the branch taken follows the `code` when the message text is
  altered. (R30)
- [ ] A search of the three koto skills finds each new `code`, both option
  names, and the flush-then-`koto next` sequence. Their evals are run and the
  results are in the pull request that changes them. (R31)
- [ ] Release checklist item, checked by comparing merge and tag times: the
  pull requests for R28, R29 and R30 are merged before the tag of the koto
  release containing R1 and R7 is created. (R32)

Non-functional:

- [ ] A test records, as a constant, the number of bucket requests a
  successful `koto next` with evidence makes at v0.50.0, and asserts that the
  count after this work is no higher. (R33)
- [ ] With every bucket request failing, `koto next` with evidence makes no
  more than twice the requests the successful case makes. (R34)
- [ ] For a session with no bucket record, `koto init`, `koto next` with
  evidence, `koto context add`, `koto session cleanup` and `koto status`
  produce the stdout and exit status they produce at v0.50.0, with the cloud
  settings complete and with them absent. (R35)
- [ ] No test for the criteria above is behind a feature flag, and no test in
  the suite asserts exit 0 from a writing command whose required object failed
  to reach the bucket without the offline option or the override. (R36)

## Out of Scope

- The name index's operator experience: hints, entry caps, a read-only report
  (koto#637, koto#640, koto#641, koto#642, koto#678). Those are reads.
- Sessions that land under another directory's prefix after a rebind or an
  import, and prefixes that depend on the working directory (koto#702,
  koto#639, koto#700, koto#695). R1 compares buckets, not prefixes.
- Reducing the request cost of a cloud tick or a context read (koto#512,
  koto#551). R33 only forbids adding to it.
- A minimum koto version recorded in the bucket (koto#669).
- Making a local write and a bucket write atomic with each other. This work
  reports the gap; it doesn't remove the possibility of one.
- Any change to how the cloud backend continues a session (koto#681). The
  behaviour works; only the help text is stale, and the plan corrects it
  without a requirement.
- The real-bucket integration job. Every criterion here runs against the
  in-process bucket; widening the real-bucket job is separate.

## Known Limitations

- A worker that exits after a failed push still leaves the bucket short. The
  difference is that the worker now knows, and whoever reads its exit knows.
- Scripts that ignored a degraded bucket will stop. That is the intended
  effect, and it will surface as failures in callers the first time a bucket
  has a bad hour.
- A cloud session that was already written to locally by a wrong-store process
  before this ships has a local log ahead of the bucket. The first command
  with the right store pushes it under R9; if another host advanced the bucket
  in between, the result is the conflict R12 reports, to be settled with
  `koto session resolve`.
- R18 covers one host. Two hosts writing one session still resolve through the
  conditional write and the conflict it reports.

## Decisions and Trade-offs

**A failed push fails the command and keeps the write owed.** Decided by the
owner on 2026-12-14. The alternatives were to keep today's warning, or to roll
the local write back so that local and bucket never differ. Warnings aren't
read by the callers that matter. Rolling back would discard work the agent
already did and would itself be a second write that can fail. Keeping the write
and failing loudly loses nothing and tells the caller the truth.

**A wrong-store write is refused, with an explicit override.** Decided by the
owner on 2026-12-14. The alternatives were to warn, or to make koto pick the
backend from the session's record and reach for the bucket itself. Picking the
backend from the record would need credentials the process doesn't have in
exactly the cases at issue, so it would turn into the push failure anyway, one
step later and with a less direct message.

**The required set is what a second host needs to continue.** State log,
template, context and version record fail the command; summary, name-index
entries, pointers and pins don't. The alternative was to fail on any owed
object. Name-index and summary writes fail more often and are rebuilt from the
required objects, so failing on them would stop runs whose record is intact.

**Offline is per invocation only.** A configuration switch would recreate
today's behaviour for anyone who set it once and forgot.

**The store comparison is by backend and bucket, not prefix.** Prefix
mismatches have a different cause and their own issues; folding them in would
make this work depend on that one.

**`koto context add` is the model, not the exception.** It already exits
non-zero on an unconfirmed upload. The other writing commands move to its
behaviour; it doesn't move to theirs.

**Caller changes are requirements of this work.** R28 to R30 live in other
repositories. They're listed here because enforcing R1 without them breaks the
hooks on the first reclaim, and that ordering is part of what "done" means.
