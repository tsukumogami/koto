---
schema: design/v1
status: Current
problem: |
  koto has no record of what a stopped session waits for. Adding one means a
  new kind of fact on a session's log that three paths write (an agent's
  command, the engine on entering a template state, and a tool-call hook that
  sees the session go back to work), that a pure read can turn into "armed or
  not, which needs block", and that programs outside koto can find by harness
  session id within a few seconds.
decision: |
  A wait is two additive events on the waiting session's own log,
  `wait_recorded` and `wait_ended`, written by `koto wait set|clear`, by the
  advance loop for template states that carry a `wait:` marker, and by a
  hidden `koto wait touch` that the plugin's every-tool hook runs when a flag
  file says a wait may be in effect. An end caused by a koto write is derived
  at read time from an allowlist of activity events. A pure read in the
  reader crate computes met states, armed and its reason, the blocking mark
  and a dialog tag per need; lookup by harness id goes through one pointer
  key on the root anchor, and a session's terminal tick rings the sessions a
  `waited-by` link says wait on it.
rationale: |
  The event log is already append-only, timestamped, read by the reader
  crate and tolerant of unknown events, so it gives history, parity and
  backward compatibility with no new store. Deriving activity ends from the
  log avoids touching every write path. A flag file keeps the hook's common
  path to one file test, and the pointer keeps lookup off a scan. Only inert
  koto calls, the question tool and a subagent's calls are exempt from ending a
  wait, so a session that works doesn't read as stopped. A need a wait named
  stays blocking after the wait's end, until the session takes that back: the
  end says that somebody made a call, not that the question was answered.
upstream: docs/prds/PRD-declared-waits.md
decision_provenance: inline-resolved
---

# DESIGN: Declared waits

## Status

Current

## Context and Problem Statement

A session's wait is a fact koto doesn't hold today. Today's koto has pieces
that look like waits, but none of them is a record. Gate-blocked status is
derived at read time from the last gate result. The "temporal" blocking
category marks `children-complete`, `request-leg`, pending polls and running
background actions as waits in a `koto next` response, and stores nothing. The
per-session wake file under `~/.koto/wakes/` carries content-free "look again"
lines, rung by a request leg's result, an answer to a decision, and an
escalation to a session. No subscriber is recorded and no wait is named.

The PRD asks for four things that koto has to build.

**A record three writers share.** An agent declares or clears its own wait
with one command (R1-R3). The engine records a template state's wait when the
session enters the state and on every tick that leaves it there, and ends it
when the session leaves (R14-R16). And something has to notice the session
going back to work, which koto can't see directly because it has no notion of
a turn. The PRD settles that the first koto write by the session, or the first
non-koto tool call the koto plugin's hook observes, ends the wait (R19). A
turn that does neither, such as a keep-alive wake, leaves it alone (R20).

**A read that is a pure function of stored facts.** Each item has a met state
(`true`, `false`, `unknown`) that koto computes for `session`, `need` and
`time` items from its own records and clock (R5). From the items and their
signals the read derives `armed` and one reason from a closed set (R9). From
the wait and the session's raised typed needs it derives which needs are
blocking (R10-R12). The same computation has to run inside the shared reader
crate, `koto-session-reader`, which other programs link (R28). That crate is
read-only by lint, so the derivation can't depend on anything it can't read.

**Lookup by harness session id.** niwa and bunki know a session by the id the
harness gave it, not by a koto session name. The read must accept that id and
find the wait most recently recorded by that harness session, across every
anchor koto opened for it (R25). It must return in under a second, touching
only the local store (R27). niwa's answer commands get 5 to 20 seconds; bunki
gives each koto call 3 seconds.

**A signal for `session` waits.** A `session` item is armed by koto itself:
when a named session reaches a terminal state, koto rings the waiting session's
wake file (R8). Today only the request-store dispatch path rings. A child's
terminal tick appends `ChildCompleted` to its parent's log without ringing, and
a session named in an ad-hoc wait has no link back to whoever waits on it.

The affected code:

- the event payload enum in `koto-session-reader/src/engine/types.rs`
- the advance loop in `src/engine/advance.rs`, where `clear_on_entry` already
  runs a per-entry write
- the template source and compiled types (`src/template/compile.rs`,
  `koto-session-reader/src/template/types.rs`)
- the decisions reader that resolves typed needs (`resolve`, `is_open`,
  `decisions raised`)
- the wake signal (`src/engine/wake_signal.rs`)
- the koto-skills plugin's PreToolUse hook, matched to Bash today
  (`plugins/koto-skills/hooks/pre-tool-use-agent.sh`)

## Decision Drivers

- **One source of truth per fact.** Blocking is read from the wait, not stored
  on the need (PRD decision). The same principle applies to "over": whatever
  ends a wait must be derivable from the log, not kept in a second store that
  can disagree with it.
- **The reader crate computes the read.** Every input to the read has to be in
  the session store or passed in (the current time), so `koto-session-reader`
  gives the same answer as the command (R28).
- **Additive storage.** Sessions created before this feature, and logs read by
  the previous koto release, keep working: new event variants are additive,
  unknown events degrade to `Unknown`, and the schema version stays put (R29).
  Templates without the marker compile byte-for-byte as before (R18).
- **The hook is nearly free when nothing is waiting.** The PreToolUse
  hook runs on every tool call in every session that has the plugin. With no
  wait in effect it may add at most one file-system call (R30). Most of the
  time nothing is waiting, so the common path must not start koto.
- **Fast lookup by harness session.** The read by harness id must not scan the
  session store (R25, R27).
- **No network in the read.** koto doesn't query CI providers or the harness
  (R5).
- **Reuse existing patterns.** `clear_on_entry` for per-entry engine writes;
  `koto/links/held-by` for links between sessions; the wake file's `ring` for
  signals; the hook's existing classifier for "is this shell call koto?".

## Considered Options

### Decision 1: Where the wait lives and how its end is represented

Resolved inline.

A wait has three writers and many readers. Whatever holds it must keep the
history a fleet watcher needs ("this wait ended, when, and why") and be
readable by the reader crate. A context key that the session can write to
must not let ordinary writes disagree with it.

Key assumptions:

- Every write a working session makes through koto appends at least one
  activity-class event (defined below) to the session it writes to.
- The `koto/` context namespace stays reserved for koto's own bookkeeping, so
  writes under it are not the session working.

#### Chosen: two additive events on the waiting session's log, with activity derived

Recording a wait appends `wait_recorded` to the waiting session's own event
log. Ends that koto or the engine knows about append `wait_ended` with a
reason:

- `replaced`: a new record
- `cleared`: `koto wait clear`
- `transition`: leaving a marked state, or a rewind
- `session-ended`: the session's terminal tick
- `activity`: the hook path, Decision 2

An end caused by a koto write isn't written. The read derives it: the wait is
over, reason `activity`, at the first activity-class event after its
`wait_recorded`. The activity class is an allowlist in the reader crate. It
holds the events a session writes when it works:

- evidence submitted, and transitions;
- `context_added` for keys outside `koto/`;
- the decision records the session itself writes: raising, settling and
  withdrawing its own needs, and answering one addressed to it.

These are not activity:

- events that others write into a session's log: `ChildCompleted`,
  request-leg and audit events, and an answer someone else records on this
  session's need, which is the very thing a need wait waits for;
- read logs and directive deliveries, which a `koto next` that only looks
  writes;
- link keys under `koto/links/`.

`anchor_activity` is written on the anchor's log, not the session's, so it
never takes part. A new event type ends no wait until someone adds it to the
list, so the allowlist fails closed.

This reuses the log's existing properties: it is append-only and
timestamped, the reader crate already parses it, and older koto degrades
unknown variants to `Unknown`. That covers R26 through R29 with no schema
version change. Deriving the koto-write end means no write path in koto
changes, and the end can't disagree with the log.

#### Alternatives Considered

- **A context key `koto/wait/current`, last write wins.** It is cheap to read,
  but it loses the ended record and its reason. It would also make the reader
  crate treat a context key as state, the pattern typed needs avoided for
  open and closed questions.
- **An explicit `wait_ended{activity}` on every koto write path.** This gives
  the same answer as the derivation, but it touches every verb, and a new verb
  that forgets it fails silently.
- **A separate store under the koto home.** That is a second source of truth,
  which can disagree with the session after a crash and doesn't follow the
  session backends.

### Decision 2: Lookup by harness session id, and the hook's cheap check

Resolved inline.

niwa and bunki ask by harness session id. The PreToolUse hook runs on every
tool call and must cost almost nothing when no wait is in effect.

Key assumptions:

- `KOTO_ANCHOR` names the calling harness session's current anchor whenever
  the plugin is installed, and the root anchor's name is derivable from it
  (`anchor-<id>`, without a `-sN` successor suffix).
- The hook payload carries the harness session id (`session_id`).

#### Chosen: a pointer on the root anchor, plus a flag file the hook tests

Recording a wait, when the caller has `KOTO_ANCHOR`, also writes the context
key `koto/wait/pointer` on the root anchor of that harness session. The key
holds the waiting koto session's name and the `wait_recorded` event's
sequence number, which is also the wait's id (`w-<seq>`). The record carries
the harness id in `harness_session`. `koto wait show --harness-session <id>`
fetches that one key and reads the named session. The read accepts the
pointer only when the record at that sequence exists and its
`harness_session` equals the id asked about; otherwise it fails with
`store_unreadable`, never an answer. It doesn't scan: a harness id with an
anchor but no pointer reads `none-declared`, and an id with no anchor is an
error.

The writes go in a fixed order: the record, then the pointer, then the flag.
A crash after the record and before the pointer leaves the harness-id read
showing the previous pointer's wait, or `none-declared`. The read by session
name is right in every case, and the next record repairs the pointer. The
harness id taken from `KOTO_ANCHOR` must match `^[A-Za-z0-9_-]{1,128}$`
before it's used in a key or a path. A record whose anchor id fails the check
records the wait and writes neither the pointer nor the flag.

Recording also creates the flag file `<koto home>/waits/<harness id>`, which
means "a wait this harness session recorded may be in effect". The plugin's
PreToolUse hook runs on every tool call, reads its input with `cat`, and does
one `[ -e ]` test on the flag.
When the file is absent, the hook does nothing more. When it is present and
the call is not exempt (Decision 6), the hook runs
`koto wait touch --harness-session <id>`. That command follows the pointer,
appends `wait_ended{activity}` if the wait is still in effect and its
`harness_session` is that id, and removes the flag. It removes the flag on
every exit, failures included, so a broken store can't make every later tool
call start koto. Appends go through the backend's existing per-session append
path, so a `touch` racing another write can't corrupt the log. Every explicit
end also removes the flag. The flag is created with no-follow semantics in a
0700 directory, so a planted symlink can't redirect the write. The flag is a
hint and never a record: a stale one costs a single koto call, and a missing
one only means the hook path doesn't fire while the koto-write path still
does.

**Hook presence (R32).** A wait in a harness session the hook never sees can
only end by a koto write, so it can read as waiting for as long as the
session works. The read says when that may be the case. On a shell call whose
command's first word is `koto`, the hook writes the stamp file
`<koto home>/waits/<harness id>.hook` instead of testing the flag. Every
wait is recorded during such a call: `koto wait set` for a declared wait,
`koto next` for a template's. Recording checks the stamp for that harness id
and stores `activity_hook` on the `wait_recorded` event: `seen` when the
stamp exists and was written in the last 60 seconds, `unseen` otherwise, and
`unseen` when the caller has no valid harness id. The hook fires before the
command runs, so in a session with a working hook the declaring call stamps
before the record checks. The value is fixed at record time and the read
takes it from the log, so the reader crate computes it too (R28). On a
non-inert koto call the hook still has to end a wait, so it runs `touch` in
the foreground, before the call it answers, and `touch` tests the flag
itself and exits when it is absent. Running it in the background would let
a `touch` still in flight end the wait that the call it answers (a `koto
next` entering a marked state) has just recorded. Either way the hook makes one file-system call per tool call (R30).
A reader treats `unseen` as "can't tell" for armed and for blocking.

**Host attestation
([koto#1028](https://github.com/tsukumogami/koto/issues/1028)).** A session
that runs no koto hook, started and resumed by a host program, can only ever
record `unseen`. When that program is the only thing that sends the session
back to work, it can take over ending the wait: `koto wait set
--ended-by-host <program>` records `activity_hook: host` with `ended_by:
<program>`, and the program promises to end the wait (`clear`, or a new
`set`) before or as it resumes the session. A reader trusts `host` as it
trusts `seen`. The promise sits in the record, so every reader gives the same
answer without knowing how the session was launched. The flag is refused
whenever `KOTO_ANCHOR` is set, since a session with its own hook records
`seen`. A `host` record naming no program reads `unseen`. The derived
`activity` end still applies on top. The bound: the program can only end the
wait before turns it sends itself, so a person typing into the session
directly leaves a host wait reading armed until the program's next pass
clears it. The record carries the program's name, not its pass interval:
koto can't check an interval, a reader would trust the wait the same way
whatever it said, and the number would go stale if the program's
configuration changed while the wait stood. The program documents its own
bound.

#### Alternatives Considered

- **A once-per-session stamp compared to `recorded_at` at read time.** It
  needs an existence test before the write on every call, which is a second
  file-system call (R30). It also puts a local file into the read, which the
  reader crate can't see (R28).
- **An index file under the koto home as the lookup.** Fast, but it is local
  only and a second store. The pointer lives in the session store and follows
  its backend.
- **A scan for the latest `wait_recorded`.** That breaks R25 and R27 on a
  large store.
- **The hook calls koto on every tool call.** That starts a koto process per
  tool call and breaks R30.

### Decision 3: Template marker syntax and engine integration

Resolved inline.

A template state that means "waiting" should record the wait with no agent
step. Templates that don't use the marker must not change by a byte.

Key assumptions:

- The log identifies a state's entry (the event that entered it), which
  `pending_clearing` already relies on.

#### Chosen: a typed `wait:` list per state, recorded on entry and on every staying tick

```yaml
states:
  await_children:
    wait:
      - kind: session
        children: true
  await_ci:
    wait:
      - kind: checks
        ref: "{{PR_URL}}"
        checks: ["build", "test"]
        signal: { kind: watcher, name: ci-relay }
```

Each entry carries `kind`, the kind's target fields, and an optional `signal`.
Target strings accept `{{VAR}}` substitution, and `context:<key>` reads a
context key at record time. `session` items accept `children: true`, meaning
the sessions this state dispatched.

`SourceState` gains a typed `wait` field. Its `deny_unknown_fields` setting
and a kind/target check in `compile()` give R17's compile error naming the
state. `TemplateState` gains `wait: Vec<WaitItemSpec>` with
`skip_serializing_if = "Vec::is_empty"`, so templates without the marker hash
as before (R18).

In the advance loop, after the state's entry work and next to the
`clear_on_entry` step, a `pending_wait` check decides whether the current
entry owes a record. Entering the state owes one. So does a tick that stays
in the state, unless a wait the agent declared since the entry is still in
effect when the tick starts. Then the agent's declaration survives (R15).
The check runs before the tick writes anything. A tick that only looks
writes no activity-class event (Decision 1), so it can't end the declared
wait it is checking. A tick that submits evidence is activity: it ends the
declared wait, and the tick records the state's wait in its place. Leaving the
state, or rewinding out of it, writes `wait_ended{transition}`. A tick that
errors writes nothing.

#### Alternatives Considered

- **A marker in the markdown body.** The body is directive text. Nothing
  structural is parsed from it beyond headings, so a typo would pass compile.
- **Deriving the wait from existing gates.** A `children-complete` gate would
  imply a `session` wait, but this covers one case, can't express `checks` or
  `next-instruction`, and changes every existing template, which breaks R18.
- **Recording on entry only.** The first activity in the state would end the
  wait, and nothing would put it back.

### Decision 4: CLI surface and read shape

Resolved inline.

Agents need one command to set a wait and one to clear it. Readers need a
versioned JSON read by session or by harness id. The hook needs an end it
can call.

Key assumptions:

- `koto wait touch` is hidden from help and documented only for the hook.

#### Chosen: a `koto wait` group with set, clear, show, and a hidden touch

- `koto wait set <session> --items <json | @file>` records a wait and
  replaces any wait in effect (R1, R2). Items are a JSON array of
  `{kind, <target fields>, signal?}`, the same item shape the template marker
  uses after substitution.
- `koto wait clear <session>` ends the wait with `cleared`. With no wait in
  effect it exits 0 and changes nothing (R3).
- `koto wait show (<session> | --harness-session <id>) [--format v1]` is the
  read (R24, R25).
- `koto wait touch --harness-session <id>` is the hook's end (Decision 2).

`show --format v1` returns:

```json
{
  "v": 1,
  "session": "work-x",
  "armed": true,
  "reason": "task",
  "wait": {
    "id": "w-000041",
    "source": "declared",
    "recorded_at": "2026-12-17T20:40:00Z",
    "activity_hook": "seen",
    "items": [
      {"kind": "checks", "ref": "https://...", "checks": ["build"],
       "met": "unknown", "signal": {"kind": "task", "id": "b7"}}
    ],
    "ended_at": null,
    "ended_reason": null
  },
  "needs": [
    {"identity": "a1b2/000000000007", "need_kind": "check",
     "blocking": false, "dialog_tag": "[need a1b2/000000000007]"}
  ]
}
```

`show` also takes `--dialog-text <text | @file>`. With it, the read adds a
top-level `dialog_need`: the identity of the blocking need whose
`dialog_tag` appears in the text, or `null`. Only this session's needs that
read `blocking: true` are matched (Decision 6).

A read that can't answer never prints an answer-shaped document. It exits
non-zero and prints `{"v": 1, "error": {"code": "<code>", "message": "..."}}`
on stdout, with these codes:

| exit | code | meaning |
|------|------|---------|
| 1 | `unknown_session` | no session by that name |
| 1 | `no_anchor` | no anchor for that harness session id |
| 3 | `store_unreadable` | the log or the store couldn't be read or parsed |

A reader treats any non-zero exit, any `error` object, and any `v` it doesn't
know as "can't tell". None of them means "no blocking need" or "unarmed".
A reader treats a wait whose `activity_hook` is `unseen` as "can't tell" for
`armed` and for every need's `blocking`. It never takes such a wait as a
trusted armed stop or a trusted blocking mark (R32). The skill and the read's
doc comment both state this.

`armed` and `reason` sit at the top level so that they are in the same place
whether a wait exists or not. `wait` is `null` only when nothing was ever
recorded. After an end it stays, carrying `ended_at` and `ended_reason`, so a
fleet reader sees that the wait is over and doesn't wake the session again.
`set` refuses a target session whose dispatcher anchor isn't the caller's
`KOTO_ANCHOR`, when that variable is set (R1).

#### Alternatives Considered

- **Flags per kind.** These read well for one kind and become unmanageable
  for combinations and signals.
- **Folding the verbs into `koto session`.** `session` covers the lifecycle of
  sessions; a wait is its own record with three writers.
- **Dropping the wait from the read once it ends.** That loses the ended
  record a watcher needs.

### Decision 5: Signalling `session` and `need` waits

Resolved inline.

R8 makes `session` and `need` items armed by koto. For a session named in an
ad-hoc wait, nothing links back to its waiter today.

Key assumptions:

- The terminal tick has one place to hook: where
  `append_child_completed_to_parent` runs in `src/cli/mod.rs`.
- A ring never fails the command that sends it (existing behaviour).

#### Chosen: reverse links on named sessions; ring at the terminal tick

Recording a wait with `session` items writes `koto/links/waited-by/<waiter>`
on each named session, following the `koto/links/held-by` precedent. A
session's terminal tick reads its `waited-by` links and calls
`wake_signal::ring` for each waiter whose current wait still names it. That
check is what stops a hostile link: a link naming a session that isn't
waiting on this one rings nothing. When the waiter's log can't be read, the
ring is sent anyway, since a ring only means "look again". Session names are
validated against koto's session-name rule before they go into a key. Links
aren't removed when a wait ends. A stale one costs one check at the terminal
tick, and links go away with the named session. Retention ignores
`waited-by` links: waiting on a session doesn't keep it, so a named session
is removed on its usual terms, and the waiter's read finds it gone (met,
with `note: "gone"`).

For `need` items, R4 restricts them to needs the declaring session raised,
so the waiter is the raiser, and the existing `ring_asker` reaches it when the
need is answered. A settle or a withdrawal is the raiser's own act and doesn't
ring. It is a koto write by the waiting session, which ends the wait by R19
anyway.

#### Alternatives Considered

- **Ringing on `ChildCompleted` only.** That covers a parent's children, not a
  session named in an ad-hoc wait.
- **Computing met on read with no ring.** The read gives a met state, but no
  signal ever goes out, so `session` would not be armed.

### Decision 6: Which tool calls end a wait, and how a dialog binds to its need

Resolved inline.

R19 ends a wait at the session's first action after recording it. A session
that declared a wait and then keeps reading, editing or writing files is
plainly working, so any tool call has to count, or the session reads armed
while it works: a false armed stop. Three exceptions matter. A subagent's
call is not the session's: the session may have stopped to wait for that very
work, or for an answer beside it. And two concern a watcher that decides
whether a question dialog standing in a session may stand, which it does by
reading the blocking mark. If opening the dialog ended the wait, the session
would read as unarmed at the moment the watcher reads it. And the watcher has
to tell "this dialog asks the blocking need" from "an unrelated question while
a blocking need exists".

Key assumptions:

- The plugin's hook sees every tool call on the harness the plugin ships for.
  A harness whose hooks see only shell calls is covered by the fallback
  below.
- Readers that act on dialogs can read a dialog's text.
- An untagged dialog reads as unrelated, which fails closed.

#### Chosen: every tool call ends the wait except three; a tag binds a dialog to its need

The plugin's PreToolUse hook matches every tool. When the flag file says a
wait may be in effect, a call ends it (`koto wait touch`) unless it is one of
these:

1. a shell call that is a single inert koto command. The rules:
   - its first word is `koto`, after optional `KOTO_*=value` assignments
     only;
   - it contains no command separator, pipe, redirection, subshell or
     substitution (`;`, `&&`, `||`, `|`, `&`, `<`, `>`, newline, `(`,
     `` ` ``, `$(`);
   - its verb is on a short allowlist of koto verbs that run nothing: the
     `koto wait` verbs, `koto status`, `koto context get|exists|list`, and
     the read-only `koto decisions` and `koto session` verbs.

   `koto next` isn't on the list, because it can run command gates and
   actions. Not exempting it costs nothing: a staying tick in a marked
   state records the wait again (Decision 3). `koto status x && make` and
   `PATH=/tmp koto status x` are not exempt;
2. the harness's question tool;
3. any call a subagent makes. The harness puts `agent_id` at the top level of
   such a call's payload and leaves it out of the session's own. The hook asks
   `jq`, and only when the flag is there and the payload holds that text at
   all. Without `jq`, or with a payload `jq` can't read, the call counts as the
   session's.

A call that waits on the person for a need named in the wait is covered by
the first two, so it needs no exemption of its own. While a dialog is open, the
dialog is the call. A wait on the person through koto (reading or waiting
on the answer) is a koto call. Shirabe's question paths run their own shell
steps (`shirabe question render`, `raise`, `answer`) either before the wait
is declared or after the dialog closes, and both orders are fine. The rule
those paths follow is "render and raise, then declare, then open the
dialog", the same declare-last rule the skill teaches. An earlier draft had a
`KOTO_WAIT_KEEP=1` marker for other waiting calls. It's dropped because no
current path needs it, and any shell call could carry it, so an agent could
prefix real work with it and read as blocked while working. Without it,
`KOTO_WAIT_KEEP=1 make` ends the wait like any other call, and a test pins
that.

The harness's tool names appear only in the plugin's hook, which is
harness-specific already, never in koto core.

On a harness whose hooks see only shell calls, a non-shell call can't end the
wait. There, that harness's plugin runs `koto wait touch` from its turn-start
hook, so the wait ends at the next turn the person or a signal starts. A
keep-alive turn is not such a turn (R20). koto ships a plugin for one harness
today, and its hook sees every tool, so the fallback is a rule for future
plugins, not code in this release.

Each open need in the read carries `dialog_tag`, the string
`[need <identity>]`. Whatever asks a need through a dialog puts that tag in
the dialog's text. Shirabe's question-asking paths insert it themselves: that
work builds on this field, and doesn't rely on the agent remembering. The
koto-user skill tells an agent asking by hand to do the same. `koto wait show
<session> --dialog-text <text>` returns `dialog_need`, the blocking need whose
tag the text carries, or `null`. Only the needs of the session named in the
read that read `blocking: true` are matched. A tag copied from another
session's need, or from one of this session's non-blocking needs, gives
`null`: the dialog is an unrelated question.

**What takes a blocking mark back
([koto#1451](https://github.com/tsukumogami/koto/issues/1451)).** The read
derives the marks from every wait in the run's logs, not from the last one
alone (`Marks` in the reader crate). A need is blocking from the wait that
names it on. Three things take that back:

- a wait the session itself declares without the need. It replaces what all
  earlier waits named;
- a clear of the wait recorded last, when that is the session's own. It leaves
  alone what a host program's wait named;
- leaving the state whose marker named it, for that naming only.

While the session stays in a state, a tick that records the state's wait again
only adds to what the marker named there. The marker may read another need from
its context key by then, and the first one is still open. After a clear or an
own declared wait, the next such tick names only what the marker names then.

Every other end leaves the marks alone. A wait is the session's own when its
`activity_hook` is `seen` or `unseen`. One recorded with `host`, or with no
value or one the reader doesn't know, only ever adds marks. `wait_ended` names
nobody, so a clear counts as the act of whoever recorded the wait it ends. That
has two limits: a host program that clears a wait the session recorded itself
takes its marks back, and a session's clear after a host's wait takes nothing
back, where its own `set` does.

A clear for a wait that is over appends `wait_ended{cleared}` once more, and
only when an open need is still marked. The read takes the first end of a wait,
so older readers see no difference. Where a wait event or an earlier log of the
run can't be read, and that decides a mark, the read refuses with
`store_unreadable`. A clear after a wait of the session's own whose id can't be
read is such a case: it may or may not be a clear of that wait. The session's
next own `set` settles it. A log from an earlier member of the run that isn't on
this machine isn't noticed, because the run ends there for koto, and that
member's needs aren't listed either.

A wait a subagent records under its parent's `KOTO_ANCHOR` carries no harness
session and reads `unseen`, so it takes neither the pointer nor the flag of the
parent's wait, and no tool call ends it. koto knows it by `KOTO_AGENT_ID`, which
the plugin's hook sets on a call whose first word is `koto`, with `jq`. Where
the variable is missing, the wait counts as the parent's.

Tests pin these cases:

- an Edit or a Read call after a declared wait ends it;
- a subagent's call leaves it standing, and a named need stays blocking after
  that call and after the session's next own one;
- a question-tool call leaves it standing;
- an inert koto call leaves it standing; `koto status x && make`, `PATH=/tmp koto status x` and `koto next x` end it;
- `KOTO_WAIT_KEEP=1 make` ends it;
- no flag means no koto call;
- `dialog_need` is `null` for another session's tag and for a non-blocking
  need's tag.

#### Alternatives Considered

- **Bash calls only end a wait.** That's cheap and gives the dialog exemption
  for free, but a session that keeps editing files reads as armed and blocked
  while it works.
- **The hook records a dialog-to-need binding when it sees the question
  tool.** That builds koto's record from the harness's payload fields, and
  the binding would have to be cleaned up when the dialog closes.
- **The agent records the dialog's call id on the need.** The agent doesn't
  know the call id before it makes the call.
- **Matching on question text.** Agents rephrase.

## Decision Outcome

The six decisions make one mechanism. A wait is two event types on the
waiting session's own log, `wait_recorded` and `wait_ended`. Three writers
produce them:

- `koto wait set` and `koto wait clear`, run by the agent;
- the advance loop, on entering or staying in a marked template state, and
  on leaving it or reaching a terminal state;
- `koto wait touch`, which the plugin's tool-call hook runs when a flag file says
  a wait may be in effect.

An end caused by a koto write is never written. The read derives it from the
first activity-class event after the record.

The read is a pure function over three inputs: the waiting session's log, the
states of the sessions and needs its items name, and the current time. It
lives in the reader crate as `waits::read`, and `koto wait show` calls it, so
a program that links the crate gets the same answer (R28). From the items it
computes each met state, `armed` and its reason. From the session's raised
needs it computes the blocking mark and the dialog tag. Lookup by harness id
goes through one pointer key on the root anchor.

Two signals are new and both are small. A session's terminal tick rings the
sessions that a `waited-by` link says wait on it. And the tool-call hook's flag
test, which is all it adds on the common path.

The pieces fit together in three places. The activity allowlist excludes
`koto/` context keys: the pointer and the `waited-by` links are context writes
that would otherwise end the waits they belong to. Cross-validation found
that conflict between Decisions 1, 2 and 5, and it is resolved here. The
hook runs on every tool call, but on the common path it only reads its input
and tests the flag (Decision 2), which keeps R30's cost bound. Its exemptions
(Decision 6), inert koto calls, the question tool and a subagent's calls, keep
a wait in effect while a question dialog is open, while the session waits on
the person, and while its subagents work. And re-recording on staying ticks
(Decision 3) is the counterpart of deriving activity (Decision 1): the tick
that ends a wait as activity is the same tick that puts it back.

## Solution Architecture

### Overview

`koto wait` writes and reads a per-session wait record kept as events on the
session's log. The engine writes the same events for template states that
carry a `wait:` marker. The plugin's PreToolUse hook ends a wait when the
session makes any tool call after recording one, apart from inert koto calls and the
question tool. A pure read in the
shared reader crate turns the log, plus the states of the named sessions and
needs, into the JSON a person or a program reads.

### Components

- **Event types**, in `koto-session-reader/src/engine/types.rs`:
  - `WaitRecorded { wait_id, source: Declared | State(name), items: Vec<WaitItem>, harness_session: Option<String>, activity_hook: Seen | Unseen | Host, ended_by: Option<String> }`
  - `WaitEnded { wait_id, reason: Replaced | Cleared | Transition | SessionEnded | Activity }`

  Each needs a variant, a `pub const` name, a `type_name()` arm and a
  `Deserialize` arm, all declared before `InstructionsDelivered`.
- **Wait model and read**, a new `koto-session-reader/src/waits.rs`:
  - `WaitItem { kind, target, signal }`, with `kind` one of seven variants;
  - `current_wait(events)`;
  - `is_activity(event)`, the allowlist;
  - `read(log, lookups, now) -> WaitRead`.

  `lookups` is a trait the caller implements to answer "is session X
  terminal" and "is need N open", so the crate stays read-only.
- **Item validation**, in `src/waits/validate.rs`, shared by `koto wait set`
  and template compile. It checks kinds, target fields and signals. At `set`
  time it also resolves targets (R6): that the named session exists, and that
  the need is open and raised by this session.
- **CLI**, in `src/cli/wait.rs`: the `set`, `clear`, `show` and hidden `touch`
  verbs, registered in the clap tree in `src/cli/mod.rs`.
- **Engine hook**, in `src/engine/wait_on_entry.rs`: `pending_wait(events, state)`
  and `apply`, called from `src/engine/advance.rs` next to `clear_on_entry`.
  It writes `wait_ended{transition}` on leaving a marked state (rewind
  included) and `wait_ended{session-ended}` at terminal.
- **Template**: a `wait` field on `SourceState` (`src/template/compile.rs`) and
  on `TemplateState` (`koto-session-reader/src/template/types.rs`), with
  `skip_serializing_if` empty. Lowering substitutes `{{VAR}}` and keeps
  `context:` and `children` references for record time.
- **Links and ring**: `koto/links/waited-by/<waiter>` keys, written by
  `set`/`apply` for `session` items and read at the terminal tick next to
  `append_child_completed_to_parent`, which then calls `wake_signal::ring`.
- **Pointer and flag**: the `koto/wait/pointer` key on the root anchor, and
  the `<koto home>/waits/<harness id>` flag file. Both are written by
  record. The flag is removed by every explicit end and by `touch`.
- **Plugin hook**: a new `plugins/koto-skills/hooks/pre-tool-use-wait.sh`,
  registered in the plugin's hooks file for every tool (no matcher). The
  existing Bash-matched `pre-tool-use-agent.sh` stays as it is. The new
  script reads the payload from standard input with `cat`, as the plugin's
  other hooks do: the payload can come through a socket, which can't be opened
  as `/dev/stdin` on Linux. It takes `session_id` from it with
  shell builtins (a pattern match on the JSON text), and checks it
  matches `^[A-Za-z0-9_-]{1,128}$` (exiting otherwise). On a shell call
  whose command's first word is `koto`, it writes the stamp
  `$KOTO_HOME/waits/$session_id.hook` (never through a symlink planted at
  that path) and, unless the call is inert, runs `touch` in the foreground
  (Decision 2, hook presence). On any other call it
  does `[ -e "$KOTO_HOME/waits/$session_id" ]`
  and exits when the flag is absent. When it is present, it exits without
  touching for the three exemptions:
  - a subagent's call, which has `agent_id` in its payload; `jq` looks for it,
    only when the flag is there and the payload holds that text;
  - the question tool, named by its harness tool name in this script only;
  - a shell call that is a single inert koto command (Decision 6's rule, which is
    stricter than the existing first-command classifier and lives in its own
    function).

  Any other call runs `koto wait touch --harness-session "$session_id"` in
  the foreground; it returns at once when the flag is gone. The hook never
  rejects the call.
- **Skills**: koto-user gets `wait set/clear/show`, declare-last, and
  `dialog_tag`. koto-author gets the `wait:` marker. koto-adhoc gets
  declaring a wait at a stop.

### Key Interfaces

```text
koto wait set <session> --items '<json>'     exit 0 | 2 (refused: kind, target, other session)
koto wait clear <session>                    exit 0 (idempotent) | 3 (write_failed)
koto wait show <session> [--format v1] [--dialog-text <text|@file>]
                                             exit 0 | 1 (unknown_session) | 3 (store_unreadable)
koto wait show --harness-session <id> [--format v1] [--dialog-text <text|@file>]
                                             exit 0 | 1 (no_anchor) | 3 (store_unreadable)
koto wait touch --harness-session <id>       hidden; exit 0 always
```

Item JSON per kind:

| kind | fields |
|------|--------|
| `checks` | `ref` (PR URL or commit), `checks` (array of names) |
| `session` | `sessions` (array of names), or `children: true` in a template |
| `need` | `needs` (array of identities) |
| `event` | `event` (one line) |
| `time` | `at` (RFC 3339) |
| `task` | `task` (harness task id) |
| `next-instruction` | none, and alone in the wait |

`signal` is `{kind: task, id}`, `{kind: schedule}` or `{kind: watcher, name}`.

The read's armed reasons are `none-declared`, `no-signal`, `all-met`, `koto`,
`task`, `schedule`, `watcher` and `owner`, computed as PRD R9's table says.
Its ended reasons are `replaced`, `cleared`, `transition`, `activity` and
`session-ended`.

### Data Flow

The ad-hoc path:

1. The agent opens a PR and starts a background watch.
2. It runs `koto wait set work-x --items '[{"kind":"checks",...,"signal":{"kind":"task","id":"b7"}}]'`.
   koto validates, appends `wait_recorded`, writes the pointer on
   `anchor-<harness id>`, and creates the flag.
3. The agent ends its turn. niwa reads `koto wait show --harness-session <id>`
   and gets `armed: true, reason: task`.
4. The task ends and the harness wakes the session. The agent runs `gh pr checks`.
5. The hook sees a tool call that isn't exempt and finds the flag, so it runs `touch`.
   `touch` appends `wait_ended{activity}` and removes the flag. The next read
   shows the wait over.

The template path:

1. A coordinator's `koto next` enters `await_children`, which carries
   `wait: [{kind: session, children: true}]`.
2. The advance loop, after the state's entry work, resolves the children.
   It appends `wait_recorded{source: State("await_children")}`, writes
   `waited-by` links on each child, and writes the pointer and the flag.
3. The agent ends its turn.
4. A child reaches terminal. Its tick reads its `waited-by` link and rings the
   coordinator.
5. The coordinator wakes and ticks. The tick stays in the state, since the
   gate isn't passed yet, and records the wait again. When the gate passes,
   the transition appends `wait_ended{transition}`.

The blocking need path:

1. A worker raises need N and keeps working. The read lists N as
   `blocking: false`.
2. The worker runs out of work and runs `koto wait set worker --items '[{"kind":"need","needs":["<N>"]}]'`.
   The read lists N as `blocking: true`, with `armed: true, reason: koto`.
3. The worker asks the owner through a dialog whose text carries
   `[need <N>]`. The question tool is exempt, so the wait stands. A watcher
   that sees the dialog runs `koto wait show worker --dialog-text <text>` and
   gets `dialog_need: "<N>"`, so it knows this dialog is the blocking need.
4. The owner answers, which closes N, so the read no longer lists it.
   `ring_asker` rings the worker. The worker's next tool call that isn't exempt
   ends the wait.

Had the worker made such a call before the answer, the wait would be over, with
`armed: false`, and N would still read `blocking: true`.

## Implementation Approach

### Phase 1: Events, model and read

Add the two event variants, the `waits` module with `current_wait`,
`is_activity` and `read`, and the `lookups` trait. Every writer and reader
depends on this phase, and it can be tested on its own with fixture logs.

Deliverables:
- `koto-session-reader/src/engine/types.rs` (variants)
- `koto-session-reader/src/waits.rs` and its unit tests, including the test
  that classifies every `EventPayload` variant as activity or not
- a test that an older log with no wait events reads `none-declared`, and
  one that the previous release's reader degrades the new events to
  `Unknown` (R29)

### Phase 2: CLI verbs, validation, pointer and flag

Add `koto wait set`, `clear`, `show` and `touch`, item validation (sizes,
control characters, credentials in `ref`), the pointer key, and the flag
file. Depends on Phase 1.

Deliverables:
- `src/cli/wait.rs`, `src/waits/validate.rs`, clap registration
- integration tests in `tests/wait_cli_test.rs` covering:
  - R1 through R7, R9 through R13, and R24 through R26;
  - the error codes and exits of `show`;
  - the pointer check against `harness_session`;
  - `dialog_need`: a blocking need's tag matches, while another session's
    need's tag and a non-blocking need's tag both give `null`;
  - an answer recorded by another session not ending a need wait;
  - a wait declared with no hook stamp reading `activity_hook: unseen`, and
    one declared right after a fresh stamp reading `seen`.

### Phase 3: Template marker and engine

Add the `wait` field on the source and compiled types, the compile check,
`wait_on_entry` in the advance loop, and the transition and terminal ends.
Depends on Phases 1 and 2.

Deliverables:
- `src/template/compile.rs`, `koto-session-reader/src/template/types.rs`
- `src/engine/wait_on_entry.rs`, `src/engine/advance.rs`
- `tests/wait_template_test.rs`, covering both kinds of staying tick: one that
  only looks keeps a declared wait, and one that submits evidence replaces it
- a byte-identity test over every template in `plugins/` and the test fixtures

### Phase 4: Session and need signals

Add the `waited-by` links and the ring at the terminal tick (R8). Depends on
Phase 2. Its `children: true` test also needs Phase 3, so it lands after
Phase 3.

Deliverables:
- the ring at the terminal tick in `src/cli/mod.rs`
- `tests/wait_ring_test.rs`: a ring on a named session's terminal tick, a
  ring to the raiser when its need is answered, and no ring through a link
  whose waiter no longer names the session

### Phase 5: Hook

Add the every-tool hook with its flag check, its three exemptions and the
`touch` call. Depends on Phase 2, for `touch`, the pointer and the flag.
Its tests cover these cases:

- an Edit or a Read call after a declared wait ends it;
- a subagent's call leaves it standing;
- a non-koto shell call ends it;
- an inert koto call and a question-tool call leave it standing;
- `koto status x && make`, `PATH=/tmp koto status x`, `koto next x` and
  `KOTO_WAIT_KEEP=1 make` each end it;
- a payload with a malformed session id does nothing;
- with no flag, no call other than a koto call starts koto;
- a `koto wait set` call writes the stamp, and a following `show` reads
  `activity_hook: seen`;
- every call, koto or not, makes one file-system call when no wait is in
  effect;
- a `touch` that fails still removes the flag.

Deliverables:
- `plugins/koto-skills/hooks/pre-tool-use-wait.sh`, the hooks file entry,
  and their test script

### Phase 6: Performance and parity checks

Add a benchmark over a 10,000-event session (R27) and a test that the reader
crate's read equals the command's (R28). Depends on Phases 1 through 3.

Deliverables:
- `tests/wait_cost.rs`, `tests/wait_reader_parity_test.rs`

### Phase 7: Skills and docs

Update the three koto skills and `docs/guides/cli-usage.md`, and run the
evals.

Deliverables:
- `plugins/koto-skills/skills/{koto-user,koto-author,koto-adhoc}/`
- `docs/guides/cli-usage.md`

## Security Considerations

The feature downloads nothing and adds no dependency, so supply-chain trust
doesn't apply. What it does add is input handling, a few new writes, and a
record that sessions write about themselves.

**Inputs.** Five inputs reach koto:

- the `--items` JSON an agent passes;
- the template `wait:` marker;
- `KOTO_ANCHOR`;
- the hook payload (harness session id, tool name, command);
- the `--dialog-text` a reader passes.

The harness session id becomes part of a file path
(`<koto home>/waits/<harness id>`) and a key. So every place that builds the
path or the pointer (record, `touch`, the hook, and `show --harness-session`)
accepts only ids matching `^[A-Za-z0-9_-]{1,128}$`, whether the id came from
the payload or from `KOTO_ANCHOR`. A bad id is refused:

- the hook exits doing nothing;
- `touch` exits 0 with no write;
- `show` refuses with `no_anchor`;
- record writes no pointer and no flag.

The flag is created with no-follow semantics in a 0700 directory.

Items are parsed as typed JSON with unknown fields refused. They are capped
at 64 items per wait, 200 characters for an `event`, and 2,000 for a `ref`.
Every string field refuses control characters, ANSI escapes included,
because these strings reach bunki's UI and niwa's logs and stay in the log
permanently. A `ref` URL that carries credentials (`user:pass@`) is refused.
Template values substituted from variables or `context:` keys pass the same
validation at record time.

koto never fetches a `checks` ref and never runs anything an item names.
`signal.name` and a task id are labels, not commands. Dialog text is capped
at 64 KiB; koto only searches it for tag strings and neither stores nor
echoes it. Session names in items and links are checked against koto's
session-name rule before they go into a key.

**Writes and permissions.** The new writes are:

- the waiting session's own log;
- `koto/wait/pointer` on the caller's own root anchor;
- `koto/links/waited-by/<waiter>` on the sessions a wait names;
- the flag directory under the koto home, 0700, with flag files 0600.

A hostile `waited-by` link could name any session as the waiter. It rings
only when that session's current wait still names the session going
terminal, so it can't aim a ring at a session that isn't waiting on it. The
exception is when the waiter's log can't be read; that ring means only
"look again".

`koto context add` already refuses keys under `koto/`, so an agent can't
write the pointer or a link directly. The read also checks the pointer
against the record's `harness_session`.

`set` and `clear` refuse a target session whose dispatcher anchor isn't the
caller's `KOTO_ANCHOR`. `touch` ends only a wait whose `harness_session` is
the id it was given. Without `KOTO_ANCHOR` (a manual shell, or an agent
that unsets it) the dispatcher check can't run. That matches every other
koto write: koto trusts the local user and the processes running as that
user.

The hook never rejects a tool call. It runs `touch` in the foreground, so
a `touch` can't race the call it answers. `touch` removes the flag on every
exit, so
a broken store can't make every later call start koto. Appends go through
the backend's existing per-session append path, so a racing `touch` can't
corrupt the log.

Subagent calls share their parent's harness session id. The hook tells them
apart by the `agent_id` in the payload and leaves the parent's wait alone
(Decision 6). The field is the harness's own: if a later harness drops or
renames it, a subagent's call ends the wait again, and the blocking marks
still hold.

**A record sessions write about themselves.** A wait is the session's own
claim, so a session could misstate it. The design closes the cheap way to
keep a wait standing while working:

- Only two kinds of the session's own calls are exempt from ending a wait: a
  single inert koto command, and the harness's question tool. A session whose
  subagents work reads as waiting, which it may well be.
- A command counts as inert only if all of these hold:
  - its verb is on an allowlist of koto verbs that run nothing (the
    `koto wait` verbs, `koto status`, context reads, and read-only
    `decisions` and `session` verbs);
  - the only assignments before it are `KOTO_*` ones;
  - it has no separator, pipe, redirection, subshell or substitution.
- `koto next` isn't exempt, because it can run gates and actions. Neither are
  `koto status x && make` or `PATH=/tmp koto status x`.
- There is no opt-out marker. An earlier draft had one (`KOTO_WAIT_KEEP=1`).
  It was dropped because any shell call could carry it to read as blocked
  while working. A test pins that `KOTO_WAIT_KEEP=1 make` ends the wait.

`dialog_tag` is a label, not an authenticator. A need's identity is visible
in every read, so a dialog unrelated to the need could carry its tag. The
tag lets a reader tell an honest session's dialogs apart, and nothing more.

**Residual risk, for readers to act on.** A session can declare a `task`,
`watcher` or `schedule` signal that doesn't exist (PRD R7: named signals are
recorded, not verified). Such a wait reads armed indefinitely and can hide a
stuck session from a watchdog. The flag is also local to the machine that
recorded the wait, so on a cloud store the hook path ends waits only there.
A session whose hook isn't installed, or failed when it recorded the wait,
reads `activity_hook: unseen`, and readers don't trust its armed state or its
blocking marks (R32). A hook that fired at the record and fails later in the
session isn't detectable cheaply: that wait reads `seen` and stays in effect
until a koto write ends it. Nothing expires it.
koto can't close these gaps, so the read gives readers what they need:
`recorded_at`, and the signal's kind. A watcher that acts on `armed` must cap
how long it trusts an unverified signal, measured from `recorded_at`. It must
also treat a failed read, or an unknown `v`, as "can't tell", never as
"unarmed" (Decision 4). The koto-user skill and the read's documentation
both say so.

**Data exposure.** Items may hold PR URLs, commit SHAs, task ids and one-line
event descriptions. They land in the session log, readable by whoever can
read the session store, the same people who can read context keys and
evidence today. Nothing leaves the machine except through a cloud backend
the user already configured. Credentials in `ref` are refused, and the
koto-user skill tells agents to keep secrets out of event descriptions.

## Consequences

### Positive

- A reader gets each session's wait, armed state, and blocking needs from a
  single local read, and a linked program can compute the same read without
  running koto.
- No existing write path changes. Only the advance loop and the terminal tick
  gain steps, and both are inside the engine.
- Templates without the marker don't change, and older koto reads the new
  logs.
- The hook's cost when no wait is in effect is one `cat` process, which reads
  the payload, and one `[ -e ]` test.

### Negative

- The activity allowlist is a list someone has to maintain. A new verb that
  writes an event outside it won't end waits until the event is added.
- The plugin now starts a small shell script on every tool call, not only on
  Bash calls. With no wait in effect the script reads its input, does one file
  test and exits. It has no time limit of its own: input that never ends
  holds the call until the `timeout` in the plugin's `hooks.json`.
- A harness whose hooks see only shell calls ends waits at the next turn,
  not the next tool call, once a plugin for it exists.
- Anything that asks the person has to declare the wait after its own shell
  steps and right before the dialog. A shell step run between the
  declaration and the dialog ends the wait early: the need still reads
  blocking while its dialog is open, but the session reads unarmed.
- A need stays blocking until the session takes that back, so one the session
  moved past without a word reads blocking for too long.
- The flag file is local. On a cloud store with sessions on several
  machines, the hook path fires only on the machine that recorded the wait.
- `dialog_tag` works only if agents put the tag in the dialog. A dialog
  without it reads as unrelated.
- A hook that worked when a wait was recorded and fails later in the session
  goes unnoticed: the wait reads `activity_hook: seen` and keeps reading as
  waiting until a koto write ends it.

### Mitigations

- A test enumerates every `EventPayload` variant and fails if one is in
  neither the activity list nor the explicit not-activity list, so each new
  event forces a decision.
- The koto-user skill tells agents to declare last and to tag their dialogs,
  and an eval checks both. Shirabe's question-asking paths insert the tag and
  declare the wait right before the dialog themselves, so the common path
  doesn't depend on the agent remembering.
- Readers treat a failed read or an unknown `v` as "can't tell", so a koto
  error never reads as "unarmed" or "no blocking need".
- An untagged dialog fails closed: it reads as unrelated and doesn't stand.
  That is the safe side for a watcher.
