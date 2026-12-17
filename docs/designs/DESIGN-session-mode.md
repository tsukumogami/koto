---
schema: design/v1
status: Accepted
problem: |
  koto keeps an anchor for every agent session but no mode, no record of a
  program's report that the owner is present, and no read that answers
  "interactive now, and why". The PRD fixes the read rule; this design picks
  where the three facts live, how a read finds them for one session in under
  two seconds on a store of 5,000, how writes stay whole under races, what
  commands carry them, and how a watcher reaches them without koto naming it.
decision: |
  One host-local JSON file per anchor, koto/anchor/mode, holds the mode record,
  leases, the last ended lease, an agent's switch and the latest activity,
  written read-modify-write under the anchor's lock and excluded from import.
  A read walks the session's recorded predecessors (at most 256 anchors) and
  applies the PRD's rule: a person's hand-set mode, then a live lease, then
  recent activity, then any other record, else interactive for no record.
  Five subcommands under koto session mode carry it. Writes that could extend
  presence are refused inside an agent session, except a person's set after a
  fresh, person-labelled latest input in the transcript. A workspace-owned
  adapter maps the answer for a watcher, so koto names no watcher.
rationale: |
  A per-anchor file reuses the authority key's proven write path and lock,
  keeps the read to the chain's own anchors with no index or cache to drift,
  and keeps host-local presence out of sync. A synced context key was rejected
  because another host's stale write could replace the owner's choice, events
  because every read would replay the log, and an index or copy-forward
  because a renewed lease under an old id must still count. The person check reads transcript
  labels through a positive allow-list so unknown shapes refuse. The
  in-session boundary is advisory against a hostile same-user process, which
  is accepted, as it is for the authority key.
upstream: docs/prds/PRD-session-mode.md
user_visible_surface: true
decision_provenance: inline-resolved
---

# DESIGN: session-mode

## Status

Accepted

## Context and Problem Statement

The PRD asks koto to keep, per agent session, a mode record (mode, origin,
setter, label, time), leases a program renews, and the latest activity a caller
reported, and to answer one read under a fixed rule: a person's hand-set mode
first, then a live lease, then recent activity, then any other record, and
interactive with `no-record` when there is none. The answer must follow a
session across resumes and cleared contexts, stay on the host it was written
on, and come back in under two seconds on a store of 5,000 sessions.

koto already has most of the pieces:

- Each runner id gets an anchor, `anchor-<runner id>`, whose creating
  `anchor_started` event names its predecessor when a resume or a cleared
  context gave the session a new id (`recorded_predecessor` in
  `src/session/anchor.rs`). There is no backward walk helper; the existing
  multi-hop walks go forward and scan the whole store.
- `koto/anchor/authority` is a bare file under the anchor's context directory,
  written by `write_authority` (temporary file, fsync, rename) inside the
  family lock, read without a lock, kept out of the manifest so it never
  syncs, and dropped by exact name on import (`dropped_on_import` in
  `src/session/import_links.rs`).
- `koto context add` refuses agent writes under the `koto/` prefix
  (`check_writer_key`).
- `host_env` reads `CLAUDE_CODE_SESSION_ID`; the agent-session test also
  accepts `KOTO_ANCHOR`.

What's missing is a general locked write for a koto-owned anchor key, a
backward chain walk bounded to the chain, a check that the latest prompt in a
transcript was labelled a person's, the commands, and a bench that holds the
read to its bound.

## Decision Drivers

- The read is asked on every pass of a watcher, for every session it watches.
  It must open only the asked session's chain.
- A lease must lapse with nothing running: expiry is compared to koto's clock
  at read time.
- Writes from two processes must never interleave, and a reader must never see
  half a record.
- Nothing about presence may leave the host: a mode set here must not be
  replaced by a stale copy from another host.
- Nothing inside an agent session may extend its own presence.
- koto names no watcher. Mapping koto's answer to a watcher's vocabulary is
  the workspace's job.
- The answer object must leave room for the wait design's fields, so one read
  can carry both.

## Considered Options

### Decision 1: Where the facts live

Resolved inline.

#### Chosen: one koto-owned, host-local key per anchor

Each anchor carries one bare file, `koto/anchor/mode`, holding one JSON object:

```json
{"v":1,
 "record":{"mode":"interactive","origin":"hand","set_by":"person",
           "label":"test:cli","set_at":"2026-12-17T20:00:00.000Z"},
 "leases":[{"holder":"window:main","kind":"program",
            "expires_at":"2026-12-17T20:02:00.000Z"}],
 "ended":{"holder":"dispatch","kind":"launch","how":"expired",
          "ended_at":"2026-12-17T19:55:00.000Z"},
 "agent_switch":null,
 "activity":{"at":"2026-12-17T19:59:30.000Z","label":"watcher"}}
```

Each member is optional. The file is written the way `koto/anchor/authority`
is, through a generalized form of `write_authority`: a temporary file created
exclusively with mode 0600, opened without following symlinks, fsynced and
renamed over the key, all under `lock_anchor` for the anchor's family. Every
write is read-modify-write under that lock, so two writers serialize and the
rename means a reader never sees a partial object. The key goes into
`dropped_on_import` by exact name, has no manifest entry and no event, and so
never reaches the bucket. Agents can't write it through `koto context add`,
which refuses `koto/` keys.

One file instead of three keeps a read to one file per anchor and one lock per
write. Members stay independent: R10's "nearest anchor that holds one" is
applied per member during the walk.

#### Alternatives Considered

- **Three keys (`mode`, `lease`, `activity`).** Rejected: three reads per anchor
  on the hot path and three locks' worth of ordering for no gain, since every
  write already holds the family lock.
- **An ordinary context key synced through the bucket.** Rejected: a stale write
  from another host could replace the owner's choice here, and a bucket
  fallback on a miss breaks the read bound.
- **Events appended to the anchor's log.** Rejected: every read would replay the
  log to find the current value.

### Decision 2: Walking the chain within the bound

Resolved inline.

#### Chosen: a whole-chain backward walk over recorded predecessors

A new `session::anchor_chain::walk(runner_id)` opens `anchor-<runner id>`,
reads its `koto/anchor/mode` file (absent is fine) and its `anchor_started`
event's predecessor, and repeats on the predecessor until the chain starts.
It always walks the whole chain, because live leases count from every anchor:
a program renewing under the id it knew keeps working after a cleared context.
From the walk it takes the record, the activity and the agent switch each from
the nearest anchor that holds one, the union of every anchor's leases, and the
latest ended lease. A chain of 256 anchors reads; reaching a 257th fails with
`store_unreadable`. Every name read from a link is checked against koto's
session-id grammar before it is used as a path. Chains grow one link per
re-key, so a whole walk is a handful of file opens; what the bound forbids is
a store scan, which the walk never does.

A resume link comes from a transcript hint that koto's own code calls fallible,
and is why the observed marker isn't copied forward on resume. The mode doesn't
copy anything; it reads back along the link the anchor records. A wrong link
would show a predecessor's mode, which is the same risk every chain-following
read already carries, and a set under the new id overrides it.

#### Alternatives Considered

- **Copy the record forward at each re-key.** Rejected: a lease renewed under the
  old id would not reach the copy, and copying at open time widens the anchor
  open path that a separate effort is keeping fast.
- **An index from runner id to the newest record.** Rejected: a second structure
  to keep consistent, for chains of a few links.

### Decision 3: The command surface

Resolved inline.

#### Chosen: five subcommands under `koto session mode`

```text
koto session mode set <runner-id> --mode auto|interactive --by person|agent --label <label>
koto session mode launch <runner-id> --mode auto|interactive --by person|agent --at <rfc3339> --label <label>
koto session mode lease <runner-id> --holder <label> [--for <seconds>] [--release]
koto session mode activity <runner-id> --at <rfc3339> --label <label>
koto session mode get <runner-id> [--window <seconds>]
    [--caller-mode <m> --caller-origin launch|hand --caller-by <who> --caller-at <rfc3339> --caller-label <label>]
    [--caller-active-at <rfc3339> --caller-active-label <label>]
```

`get` prints the PRD's R9 object. `set`, `launch`, `lease` and `activity` print
the same object as `get` would right after the write, so a caller sees the
answer its write produced. `--caller-*` flags come together or not at all.
Errors print `{"error":{"code":"…","message":"…"}}` on stdout, the shape the
newer koto commands use, with exit 2 for `no_anchor`, `invalid_value`,
`other_session` and `person_turn_required`, and exit 3 for `store_unreadable`
(a new code, defined here).

The launch lease (PRD R4a) is taken inside `launch` and inside `get` when a
caller record with origin `launch` and mode `interactive` is recorded: holder
is the launch label, kind `launch`, expiring 900 seconds after the earlier of
the launch time and koto's clock. A `set --mode auto --by agent` (or a
caller's equal `hand` record) walks the chain under each anchor's lock in turn,
newest first, and moves any live launch lease into that anchor's `ended` with
`how` `agent_auto`; program leases are untouched. When the asked anchor's
nearest record is a person's `hand` record, the agent's set leaves it and
writes `agent_switch` (label, `set_at`) on the asked anchor instead; a
person's set clears `agent_switch` on the anchor it writes, and the walk only
takes an `agent_switch` from the same anchor as the record or a nearer one. `--by agent --mode
interactive` is refused with `invalid_value`.

#### Alternatives Considered

- **One `koto session mode` verb with modal flags.** Rejected: the refusals
  differ per action (who may lease, who may set), and separate verbs make each
  refusal testable on its own.
- **Leases as `koto session lease`, outside `mode`.** Rejected: a lease means
  nothing apart from the mode read, and grouping keeps the help in one place.

### Decision 4: The person-turn check

Delegated to /decision.

PRD R3 lets a set with setter `person` through inside an agent session only
when the latest user turn in the session's transcript carries no origin label
but a person's. Task notifications, messages from other sessions, self-wakes
and any label koto doesn't know refuse with `person_turn_required`, as do a
missing or unreadable transcript, one over 8 MiB, and one not in the runner's
format. koto reads only each line's type, origin labels and time, never
message text. The check stops an agent marking its own session as a person's
choice; it doesn't try to tell a prompt delivered on a runner's command line
from typing.

Key assumptions:

- The runner writes every line that put an input in front of the model before
  the model emits the tool call that runs koto. The prompt check in
  `src/decisions/prompt.rs` relies on the same thing.
- The check is only as strong as the user's control of their own transcript
  files and process environment.
- Skill calls, subagents and background jobs act inside the turn whose input
  is latest, so a set made inside a turn a person opened counts as theirs.
- The runner's labels stay stable; when they change, the check refuses people
  until koto's fixtures and known-label list follow.

#### Chosen: latest input, positive allow-list, forward typed stream

*Locate.* The id is `CLAUDE_CODE_SESSION_ID` when id-shaped, else the id
`KOTO_ANCHOR` names. The transcript is found and opened with the helpers the
prompt check already uses (`projects_root`, `find_record`, `open_plain`), moved
out of `src/decisions/prompt.rs` into a shared transcript module rather than
copied. A missing or ambiguous record refuses. The length is taken once at
open; over 8,388,608 bytes refuses before any byte is read, and only bytes up
to that length are read.

*Classify.* A forward pass reads each complete line into a typed struct that
skips every field but the line's type, its origin kind and turn labels, its
meta, sidechain and compact-replay flags, its session id and its time; message
content is visited only to see whether it is entirely tool results. No
`serde_json::Value` is built, and no message text is held as a string. A line
is an input when it is a user line that isn't entirely tool results and isn't
a label-free turn companion, a queued-command attachment (how a peer message
or task notification enters mid-turn), or any line carrying an origin, turn
origin, prompt source or wake-up source. Only the last input is kept. Every
complete line must be a JSON object with a string type; a trailing
unterminated fragment is never parsed.

*Decide.* The set is accepted only if the last input is outside a sidechain,
not meta and not a compact replay, carries the asked session id and a
parseable time no more than 600 seconds before koto's clock, and matches the
one person shape: origin kind `human` with a turn origin absent or `human` and
a prompt source absent or one of typed, queued or suggestion-accepted.
Anything else refuses, an unknown label value and a nested-session prompt
included. The freshness bound is stricter than the PRD asks; it narrows the
window in which an agent acting inside a person's long turn can claim the
person's choice. A refusal names the failed check, never transcript text.

The rationale: it is the only option that catches input arriving mid-turn,
since counting queued-command attachments closes the gap where a peer message
enters a turn a person opened, and the positive allow-list makes an unknown or
missing label refuse. A forward pass over at most 8 MiB takes tens of
milliseconds.

#### Alternatives Considered

- **Latest turn opener only.** Rejected: it never sees queued-command
  attachments, so a set made in response to a peer message inside a person's
  turn would pass.
- **Backward tail scan with the same predicate.** Rejected: the 8 MiB cap
  already bounds a forward pass to tens of milliseconds, and a second reader
  adds chunk-boundary code for no gain. Worth revisiting if the cap rises.
- **Deny-list of known non-person labels.** Rejected: an unlabelled input, or
  one with an unfamiliar field, would pass as a person's, which R3 forbids.
- **Refuse every person set inside an agent session.** Rejected: the owner
  typing a `koto` command in their own session is the main way to set a mode
  from inside it.

### Decision 5: The lease period and the activity window

Resolved inline.

#### Chosen: 120 seconds by default for a program's lease, 900 for the launch lease, 900 for the activity window

A program renewing a lease does so on a timer while the owner is looking. 120
seconds lets a program renew every 30 to 60 seconds and still survive a missed
renewal, and keeps the worst case after a crash at two minutes. The allowed
range is 15 to 900 seconds.

The launch lease covers a person walking to a session they just dispatched:
switching to a window, finding the session, reading what it has done so far.
That takes minutes, not seconds, and a dialog dismissed during that walk is the
failure the launch lease exists to prevent. 900 seconds (fifteen minutes)
covers it with room, and it is also the upper bound on any single lease
period, so no launch lease or unrenewed program lease keeps a session
interactive with nobody in it for longer than fifteen minutes. A watcher
setting its own patience windows can rely on a session dispatched interactive
reading interactive until 900 seconds after its launch time (or after koto
first saw the launch, if that was earlier), unless an agent ends the launch
lease first; a person's activity, a program lease or a person's hand-set mode
can keep it interactive longer.

The activity window defaults to 900 seconds for the same reason, and a reader
may narrow or widen it from 1 to 86,400 seconds.

#### Alternatives Considered

- **A launch lease of 120 seconds like any other.** Rejected: two minutes is
  shorter than the walk to a newly dispatched session, so its first dialog
  could be dismissed before the person gets there.
- **A configurable launch period.** Rejected for now: one fixed number gives the
  watcher something to set its windows against. A later change can add a flag.

### Decision 6: How a watcher reaches koto

Resolved inline.

#### Chosen: a workspace-owned adapter over `koto session mode get`

The watcher's answer contract already lets a workspace point a question at a
command. A small shell adapter owned by the workspace receives the watcher's
`mode` request, runs `koto session mode get` with the watcher's own record and
activity as `--caller-*` values, and maps the answer: `interactive` true to the
watcher's `interactive`, false to `auto`, `because` to the answer's basis, the
deciding lease's holder (or the ended one, after a lease ended) to its holder. When
`koto` isn't on its `PATH`, the adapter answers from the watcher's own record
instead. When `koto` is there and exits non-zero, the adapter exits non-zero.
koto ships nothing named after the watcher; the adapter lives with the
workspace's configuration and is documented on the watcher's side.

#### Alternatives Considered

- **A koto output mode in the watcher's vocabulary.** Rejected: koto would name
  the watcher.
- **The watcher reading koto's store.** Rejected: the store's layout changes
  between releases and may live in a bucket.

## Decision Outcome

koto keeps one host-local file per anchor holding the mode record, leases, the
last ended lease, an agent's switch kept beside a person's record, and the
latest activity, written under the family lock by
temporary file and rename. A read walks back along recorded predecessors,
taking each member from the nearest anchor that holds it and leases from the
whole chain, and applies the PRD's rule at koto's clock. Five subcommands
under `koto session mode` set, launch, lease, activity and get; every write
inside an agent session is refused except an agent handing its own session to
`auto`, and a set as a person from inside needs a person-labelled turn. A
launch `interactive` takes a 900-second launch lease for the person, which an
agent's own `auto` ends and a program lease or recent activity outlasts; a
person's hand-set mode outlasts all three, with the agent's switch printed
beside it. A workspace adapter maps the read onto its watcher's contract. The
pieces fit because each reuses a pattern koto already trusts for per-session facts on one host, and
nothing about presence ever needs a background process: time alone ends it.

## Solution Architecture

### Overview

One new module owns the record and the rule, one owns the chain walk, `host_env`
gains the own-id and person-turn helpers, and the CLI gains `session mode`.

### Components

- **`src/session/mode.rs`** (new). Types for the file (`ModeFile`, `Record`,
  `Lease`, `Ended`, `Activity`), field validation (mode, origin, setter, label
  grammar, RFC 3339 times normalized to UTC milliseconds), the read rule
  (`answer(chain_facts, now, window) -> Answer`), and the writes: `set`,
  `launch`, `lease`, `release`, `report_activity`, `apply_caller`. Each write
  takes `lock_anchor` (waiting at most five seconds, else `store_unreadable`),
  reads the anchor's file, moves expired leases into `ended` (keeping the one
  that ended last), applies the change, and writes through the general
  anchor-key writer. Leases are keyed by (kind, holder), so a program lease
  never matches a launch lease of the same name; a take that would leave
  seventeen live holders on the anchor is refused with `invalid_value`. A
  read writes nothing, so `answer` derives `ended` at read time as the latest
  of the stored ended lease and any expired lease still in the file. An agent's
  `auto` over a person's `hand` record writes `agent_switch` instead of the
  record; a person's set clears it. A caller's values on `get` are applied by
  `apply_caller` under the same lock before the answer, and when no anchor
  exists `answer` runs on the caller's values alone, counting the launch lease
  a caller's launch `interactive` implies, with `anchored` false and `source`
  `caller`. The file is capped at 64 KiB; a larger one, one that doesn't parse,
  or one whose `v` isn't 1 reads as `store_unreadable`.
- **`src/session/anchor_chain.rs`** (new). `walk(runner_id) -> ChainFacts`, the
  bounded backward walk of Decision 2, with a counter of anchors opened that
  tests and the bench read.
- **`src/session/anchor.rs`** (edit). `write_authority` generalized to
  `write_anchor_key(anchor, key, bytes)`, with authority's call unchanged in
  effect; `MODE_KEY` added beside `AUTHORITY_KEY`.
- **`src/session/import_links.rs`** (edit). `koto/anchor/mode` added to
  `dropped_on_import`.
- **`src/host_env.rs`** (edit). `own_runner_id()`: the id-shaped
  `CLAUDE_CODE_SESSION_ID`, else the id `KOTO_ANCHOR` names, refusing when
  both are set and differ.
- **`src/transcript.rs`** (new, moved). `projects_root`, `find_record`,
  `open_plain` and the line-bounded reader, moved out of
  `src/decisions/prompt.rs`, which imports them back unchanged in behavior.
- **`src/session/person_turn.rs`** (new). `latest_input_is_person(id) ->
  Result<(), Refusal>`: the typed forward pass and allow-list of Decision 4,
  plus a freshness bound: the person's input must be no more than 600 seconds
  older than koto's clock.
- **`src/cli/session_mode.rs`** (new). Parses the five subcommands, enforces
  the inside-session refusals before any write (a `get` carrying any
  `--caller-*` flag counts as a write), checks a person set's target is on the
  session's own chain by walking from the session's own runner id, calls `session::mode`, and
  prints the answer or the error object.
- **`src/cli/session_anchor.rs`** (edit). The help for `koto session anchor
  correct` stops naming any other tool.
- **`benches/session_mode_read.rs`** (new). Seeds 5,000 anchors, some with
  chains and files, and times one `get` with the anchor counter checked.
- **koto-user skill** (edit). Documents the five subcommands, the read rule and
  the adapter pattern in generic terms.

### Key Interfaces

The read answer (PRD R9), for a session dispatched interactive two minutes ago:

```json
{"v":1,"runner_id":"S","anchored":true,"source":"koto",
 "read_at":"2026-12-17T20:02:00.000Z","interactive":true,"because":"lease",
 "record":{"mode":"interactive","origin":"launch","set_by":"person",
           "label":"dispatch","set_at":"2026-12-17T20:00:00.000Z"},
 "leases":[{"holder":"dispatch","kind":"launch","expires_at":"2026-12-17T20:15:00.000Z"}],
 "ended":null,"agent_switch":null,"activity":null}
```

Twenty minutes later, with nobody arriving, the same read answers
`"interactive":false,"because":"record","leases":[]` and
`"ended":{"holder":"dispatch","kind":"launch","how":"expired","ended_at":"2026-12-17T20:15:00.000Z"}`
with `activity` still null: a lapse with nobody arriving, told apart from an
agent's switch (`how` `agent_auto`), a person's switch (`because` `hand`) and a
lapse after someone was active (`activity.at` after the launch).

Errors: `{"error":{"code":"other_session","message":"…"}}`, exit 2.

### Data Flow

A watcher dispatches a session `interactive`. On its next pass it asks the
workspace's `mode` command, which runs `koto session mode get S
--caller-mode interactive --caller-origin launch --caller-by person
--caller-at T0 --caller-label dispatch`. koto finds no record on the chain,
records the launch value, takes the launch lease to T0 plus 900 seconds, and
answers interactive because `lease`. The adapter answers `interactive` with
basis `lease` and holder `dispatch`; the watcher leaves the session's dialog
standing and shows why. If the person types, the watcher's activity time rides
on later requests, and the session reads interactive because `activity` after
the lease ends. If nobody comes, the read after T0 plus 900 seconds answers
`auto` because `record`, with the dispatch lease ended by expiry and no activity, and
the watcher treats the session as unattended.

A desktop window renews `koto session mode lease S --holder window:main`
every 40 seconds while the owner looks at S, and releases it when they look
away. If the window crashes, the lease reads lapsed 120 seconds after the last
renewal.

## Implementation Approach

### Phase 1: Store, walk, refusals and set

`write_anchor_key`, the mode file with its cap and version check, the import
drop, `own_runner_id` and the `other_session` refusal, the chain walk, `set`
(including the agent's switch beside a person's record) and `get` without
caller values, the error object and the R9 answer with every member; the
bench lands here so every later phase is measured. Person sets from inside a
session are refused outright until Phase 4 adds the check.

### Phase 2: Launch values and the launch lease

`launch` with its launch lease, ended-lease tracking at write and read time,
the agent's end of the launch lease, and caller values on `get` (including the
no-anchor answer), all refused inside an agent session from their first
commit.

### Phase 3: Program leases and activity

`lease` and `release` with (kind, holder) identity and the sixteen-holder cap,
`activity` with its 60-second future bound and window, all refused inside an
agent session from their first commit, and the test that attempts every
presence write from inside a session and sees the lease still lapse on time.

### Phase 4: The person-turn check

The transcript module move, `latest_input_is_person` with a fixture per known
label, per refusal and for the freshness bound, the sentinel test, and person
sets from inside a session accepted only through it.

### Phase 5: Neutrality and documentation

The help cleanup, the test that walks every help text and output for a
watcher's name, and the koto-user skill.

Each phase ships only refused or complete surface, so no commit exposes a
write an agent could use to extend its own presence.

The watcher's side (asking the `mode` question before its own mode row, the
request and answer fields, "can't tell", the removal rule, the view, and its
own-prompt exclusion) is the watcher's work in its own repository, and the
adapter is the workspace's.

## Security Considerations

**An agent extending its own presence.** Every write that could make a session
interactive (lease, activity, launch value, caller values, a person set) is
refused inside an agent session, except a person set made while the
transcript's latest input is a person's, no more than 600 seconds old.

These refusals are advisory against a hostile agent running as the same user.
"Inside" is read from the session's environment, so an agent that strips
`CLAUDE_CODE_SESSION_ID` and `KOTO_ANCHOR`, or starts a detached process, runs
koto as a program at the shell and is trusted as one. One that sets another
session's id, or points `HOME` at a transcript of its choosing, can pass the
person-turn check against a transcript with a fresh person input. It can also
write the bare file directly, delete it (a missing record reads interactive), or hold
the anchor's lock until a person's lease lapses. koto doesn't defend against a
process forging its user's files or environment, the same posture as its
authority key. What the refusals do guarantee is that an agent using koto as
documented, including one told by a peer message to mark itself attended,
gets refused and leaves nothing recorded. Process ancestry and terminal checks
were weighed and rejected: they misfire under the runner's own subprocesses
and don't stop a detached process either. This residual is accepted, and
named in the PRD's Known Limitations as the trust a program at the shell has.

**A person's hand-set mode has no expiry.** The PRD makes it stay until
changed. An agent inside a turn a person opened can make that set as the
person; the freshness bound and the positive allow-list narrow it to a fresh,
person-labelled latest input, and the record shows the setter and time. The
bound doesn't require that no tool ran since the input; an agent acting within
ten minutes of a person's message can still make the set, which is accepted.

**The predecessor link.** A read inherits leases, records and activity along
the chain. A resume link comes from a transcript hint koto calls fallible, so
a session given a wrong predecessor inherits that predecessor's facts until a
set under its own id. This is the same risk every chain-following read in koto
carries. What the mode adds is that a wrong link now carries presence: a
predecessor's live lease or hand record decides the read. The worst case is a
person's hand-set `auto` inherited by a session someone is watching, which
reads not interactive until a set under the new id. The mode adds no new way
to choose a link.

**Fail-safe reads.** A read that can't decide exits 3 with no answer, and a
watcher configured to ask koto treats that as "can't tell": it leaves the
session alone and keeps its unit. That half is the watcher's and the
adapter's, outside koto; the PRD's watcher requirements bind it. So an unreadable store never turns into
dismissed dialogs.

**A program at the shell lying about presence.** Any process outside an agent
session can take a lease, release any holder's lease, report activity or set
a mode as `person`. That is the trust the PRD accepts: programs acting for the
owner run as the owner. The holder name is printed in every answer, so a lease
nobody expected is visible. Caller times are bounded: activity and a caller's
hand record more than 60 seconds ahead of koto's clock are ignored (so a
caller can stretch presence by at most a minute), and a
launch lease starts no later than koto's clock.

**Transcript reading.** The person-turn check reads a file the runner writes,
bounded to 8 MiB, decoding labels and times into typed fields only; message
text is never held as a string, and one runner label (a peer message's origin)
carries a body field the typed struct skips. A malformed or oversized file
answers "not a person", so the failure mode is a refusal. Accepted false
refusals: a person in a transcript over 8 MiB (about one in seven recent
ones), a person right after an interrupt notice, local command output or a
compaction until they type again, and every person set after a runner label
change until koto's fixtures follow. Setting `auto` as `agent` is never
affected, and a person can always set the mode from a shell outside the
session.

**Paths from links.** Every runner id read from a predecessor link is checked
against koto's session-id grammar before it is joined to a path, so a forged
link can't walk outside the sessions directory.

**Labels and holders.** Both are restricted to 1 to 64 characters from a fixed
set, so nothing a caller supplies can inject into a watcher's decision line
through the adapter.

**Host-local storage.** The file is excluded from sync and import by exact
name, so another host's copy never replaces this host's record. The file is
capped at 64 KiB and leases at sixteen live holders, so a caller can't grow
it without bound.

## Consequences

### Positive

- One read answers "interactive now" with its reason for any caller, and a
  watcher can build every decision on it.
- No background process: a crashed program's lease ends by time alone.
- A session dispatched interactive is interactive from its first read and
  stops being so on its own if nobody comes.
- The answer object leaves room for the wait design's members.

### Negative

- The person-turn check depends on the runner's transcript labels. A runner
  that changes them makes in-session `interactive` sets refuse until koto
  follows.
- A wrong resume link shows a predecessor's mode until a set under the new id.
- Leases on older anchors are collected from the whole chain on every read,
  which costs a file read per link.

### Mitigations

- The check fails closed, so a label change refuses rather than admits; the
  owner can still set the mode from a shell outside the session.
- Chains are one link per re-key and capped at 256, and the bench holds the
  read to its bound with the anchor counter as the primary check.
