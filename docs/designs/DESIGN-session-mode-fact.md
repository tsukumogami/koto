---
schema: design/v1
status: Planned
problem: |
  koto has no per-session mode, and no cheap way to answer, for one agent
  session, which of its questions wait on a person, whether a given dialog asks
  one, and how they closed. Every question read today scans the whole store. A
  watcher that asks on every pass needs all of this by name, for one session,
  in under two seconds on a store of 5,000 sessions, through commands that
  never name the watcher.
decision: |
  Each anchor carries a host-local key, `koto/anchor/mode`, written under a
  per-anchor lock the way the anchor's authority key is, and read by walking
  the anchor's dispatched-by links back to the start. Four commands answer by
  runner id: `koto session mode set` and `get` (with an optional starting
  value recorded once), and `koto decisions waiting` and `closed`, which find
  a chain's questions through the holds pointers its anchors already carry and
  read them through the existing bounded index. A workspace-owned adapter maps
  their output onto the watcher's contract, and five changes to that contract
  let koto's answer have the final say when a workspace opts in.
rationale: |
  Keeping the mode on the anchor reuses the one structure already keyed by the
  runner id and already followed across /clear and resume, and keeping it
  host-local matches where the watcher acts. Reading questions through holds
  pointers and the bounded index keeps each read to the chain and its
  questions without a new index, and a legacy chain falls back to the full
  scan rather than a silently incomplete answer. Plain koto commands plus an
  adapter keep koto free of any watcher's vocabulary, and an opt-in final say
  resolves the contract's additive-only rule without changing it for
  workspaces that don't use koto.
upstream: docs/prds/PRD-session-mode-fact.md
decision_provenance: inline-resolved
---

# DESIGN: session-mode-fact

## Status

Planned

## Context and Problem Statement

koto keys each agent session by its runner's session id. The session's
anchor is a koto session named `anchor-<runner id>` whose header says it's an
anchor; it is never ticked. A resume or a `/clear` gives the session a new
runner id, and koto opens a new anchor for it with a dispatched-by link back
to the one before (`src/session/anchor.rs`). Nothing points forward, so a
reader that starts from the newest id can walk back, and one that starts from
an old id can't walk forward. The PRD requires exactly the backward walk: a
read under a new id with no record of its own returns the nearest earlier
record in the chain, and a set under an old id touches only that id.

There is no session mode in koto. The nearest thing is the per-decision run
mode (`attended`, `unattended`, `unknown`) a decision records from
`KOTO_RUN_MODE`, which describes one decision, not the session. The closest
precedent for a mutable per-session fact is `koto/anchor/authority`: a
koto-owned key on the anchor, rewritten in place on this host by a temporary
file and a rename, with no manifest entry, no event, and nothing sent to the
shared bucket.

Questions live in two places. The raiser's own session records each question
it raises and every withdrawal or moot entry for it. An answer is written into
the answering session, under `koto/aimed/<raiser session id>/<decision id>`,
and the answering process rings the raiser's wake file. When a person answers
through a prompt this host checked, koto first appends a line to
`koto-verified-here` in the answering session's directory, sealed with the
host's identity from `<koto root>/host-id`; a copy pulled from the bucket or
copied by hand has no such line and reads as remote. Each question carries a
tag, `#` and eleven hex digits of the SHA-256 of its identity, which koto
shows with the question when it's put to a person, and koto can already find
a call in the runner's transcript by call id (`find_record` and `read_call` in
`src/decisions/prompt.rs`).

What's missing is any read that starts from one session. `koto decisions open
--person` opens and parses every local session's log. On a host holding 5,000
sessions that is the cost the PRD rules out: each of the three reads may open
only the asked session's chain and the sessions holding its questions and
their answers. Finding which sessions hold `koto/aimed/<raiser>/` is cheaper:
`local_aimed_holders` in `src/decisions/read.rs` lists the sessions
directory's names and checks one path in each, opening no session file. This
design keeps that listing, once per read, and counts it as within the bound:
it costs one directory read and a few thousand path checks, not a few
thousand log parses.

The PRD's requirements, restated here so this design stands on its own:

- **The mode record** (R1 to R5). A mode (`auto` or `interactive`), who set it
  (`person`, `agent`, or `starting-value`), a route label of 1 to 64
  characters from letters, digits, `.`, `_`, `:` and `-`, and a UTC time with
  millisecond precision, keyed by runner id. A set replaces the record whole,
  is refused with exit 2 (`no_anchor`, `invalid_value`) for a bad input, and
  two racing sets leave one of them whole. A read prints `v`, `runner_id`,
  `recorded`, `source` and, when there is one, `mode`, `set_by`, `label` and
  `set_at`. A read may carry a starting value: with an anchor and no record in
  the chain, koto records it once, as `starting-value` with label
  `starting-value:<setter>`; with no anchor, it answers the starting value
  unrecorded, `source` `caller`. Racing first reads record one value and both
  answer it.
- **Open questions** (R6). For one runner id and its earlier ids, the
  questions that wait on a person, each with its identity, and, given a call
  id, the identity of the question that call asks (`asked_by_dialog`), found
  by koto's tag in the call's input as the transcript records it.
- **How questions closed** (R7). For one runner id and its chain, from an
  optional time and for an optional identity: each closed question with
  `closed_at` and `how` (`answered-here`, `answered-elsewhere`, `closed`), and
  for a given identity a `question` of `closed`, `waiting` or `unknown`.
- **The watcher's three questions** (R8). `mode`, `leave-standing` and
  `reason-gone` can each be answered from one koto command's output by a
  configured command mapping it to the draft contract's words.
- **Final say** (R9, R10, R13). In a workspace that opts in, koto's mode
  answer replaces niwa's record in both directions; niwa's record supplies the
  starting value; a mode switched through niwa reaches koto first or is
  refused. The draft contract (tsukumogami/niwa#783) makes every answer
  additive, so it needs five changes, which go to niwa's contract owner.
- **The answered wake** (R11). Fixed text, written by niwa, holding three
  statements: a question the session was waiting on was answered; nothing was
  approved; read the answer where the question was raised and carry on.
- **Neutrality** (R12). Nothing koto prints names niwa; the help mention in
  `koto session anchor correct` goes.
- **Cost and safety** (R14 to R17). Under two seconds per read on 5,000
  sessions touching only the chain; no cache between invocations; a read that
  can't decide exits 3 with `store_unreadable` and prints no answer; an answer
  that came through the bucket or by hand never reads `answered-here`.

## Decision Drivers

- **Read by name, never by scan.** Each read's cost has to follow the asked
  session's chain and the questions it raised, not the store's size (R14). The
  existing scans stay as they are for the commands that use them.
- **One host's fact.** niwa and the sessions it watches run on one host, and
  the same-host rule (R17) already defines an answer by this host's identity.
  A mode that syncs through the bucket would let another host's stale write
  override a person's switch here.
- **Atomic, whole records.** Racing sets and racing first reads must leave one
  whole record (R2, R5), with no reader seeing half of one.
- **Neutral surface.** Command names, help, output and errors describe sessions
  and questions, never a watcher (R12). The contract's schema names
  (`niwa.session.question/v1`) can't appear in koto, so whatever speaks the
  contract lives outside koto.
- **Fail safe.** Any read that can't decide prints no answer object and exits 3
  (R16), so a mapping command reads it as a failure and the watcher leaves the
  session alone.
- **Reuse what koto already trusts.** Tag matching, transcript lookup, the
  verified-here note and the host identity exist and are tested; this design
  builds on them rather than adding parallel mechanisms.
- **Small surface for the plan.** The implementation should split into a few
  independently testable pieces: the record, the reads and the neutrality
  cleanup.

## Considered Options

### Decision 1: Where the mode lives and how a read follows the session

Resolved inline.

A session keeps one runner id until a resume or a `/clear` gives it a new
one, and each new id gets a new anchor linked back to the one before. The
record has to be readable under the newest id, writable under any id, and
safe against two writers at once.

Key assumptions:

- niwa and the sessions it watches run on one host, as the PRD's same-host
  scope says.
- Chains are short, one link per resume or `/clear`. A walk stops at 256
  links, and a longer chain reads as `store_unreadable`.

#### Chosen: a host-local koto-owned key on each anchor

The record is a koto-owned key, `koto/anchor/mode`, on the anchor
`anchor-<runner id>`, written the way `koto/anchor/authority` is written:
under a per-anchor lock, into a temporary file renamed over the key, with no
manifest entry, no event, and nothing sent to the bucket. Agents can't write
it, since koto refuses agent writes under `koto/`. A read opens the anchor
for the asked id; when it has no record, it follows the dispatched-by link to
the anchor before it and tries again, until it finds a record or reaches the
start of the chain. A set writes only the asked id's anchor.

This uses the link koto already writes at every re-key and the write pattern
koto already trusts for a per-session fact on one host. A read costs one
header read and one key read per anchor walked. The lock serializes
read-check-write, which gives racing first reads their create-once result,
and the rename means a reader never sees half a record.

#### Alternatives Considered

- **An ordinary context key that syncs through the bucket.** Rejected: a stale
  write from another host could replace a person's switch here, and a by-name
  get that misses locally may fall back to the bucket over the network, which
  breaks the read bound.
- **An event appended to the anchor's log.** Rejected: every read would parse
  the log to find the latest, and the log is the anchor's history, not its
  current value.
- **A separate file tree under the koto root keyed by runner id.** Rejected: a
  second home for session facts, outside the session directory that removal
  and retention already handle.

### Decision 2: Finding one session's questions without a scan

Resolved inline.

A question is raised by a workflow session the agent session holds, not by
the anchor, and its answer, withdrawal or moot entry is written into whichever
session the writer names. The open-question and closed reads must find both
sides for one runner id without listing the store.

Key assumptions:

- An anchor opened by a koto build that predates holds pointers carries no
  `holds_recorded` mark in its header, so its held sessions can't be found
  from it. For a chain holding such an anchor, the reads fall back to the full
  scan `koto decisions open` uses, for that one read: a legacy session gets a
  correct answer at the old cost, never a silently incomplete one. The cost
  bound applies to chains whose anchors all record their holds.
- The reads use the local store only, as the anchor code already does when it
  walks links: no pull, no bucket listing, no network. An answer that sits in
  the bucket and hasn't been pulled isn't seen; it would read
  `answered-elsewhere` anyway, so until the pull it reads as still waiting,
  which keeps the dialog standing.
- Finding the sessions that hold records aimed at the raisers lists the
  sessions directory once for all raisers together (a batch form of
  `local_aimed_holders`), checking one path per session directory and opening
  no session file. The bench measures it.

#### Chosen: walk the anchor chain, then read through the bounded index

From the anchor chain of Decision 1, collect the raisers: each anchor itself
and every session named under its `koto/holds/` pointers, which koto writes
when a held session is opened or ticked. Both the chain and the holds are read
through the local `ChainSource` that `koto session workflows` already uses,
which follows only pointers koto wrote under its own workspace prefix and
bounds every read. Hand those sessions to the existing `Index::bounded` over
the local backend, which reads the raisers, the writers, and the sessions
holding records aimed at each raiser, and classify every question with the
lifecycle rule every other decision read applies. A question waits on a person
when that rule says it's in effect, open, and addressed to a person. A person's
answer reads `answered-here` when `verified_here` finds this host's sealed
line for it in the holder's `koto-verified-here`, and `answered-elsewhere`
otherwise. A withdrawal, a moot entry, or any other close reads `closed`.

`koto decisions carry` and `koto decisions moot` already read questions this
way, so the new reads classify a question exactly as the rest of koto does.

#### Alternatives Considered

- **A new host-local index of answers per raiser**, appended wherever an
  answer or a pull lands an aimed record. Rejected for now: faster, but a
  second record of who answered what, which goes silently wrong the first time
  a write path forgets it. The plan keeps it in reserve if the bench misses
  its bound.
- **The full `Index::scan` that `koto decisions open` uses.** Rejected: that
  is the cost the PRD rules out.
- **The raiser's wake file.** Rejected: a wake carries no state, only "look
  again".

### Decision 3: The command surface, and where the contract mapping lives

Resolved inline.

The watcher asks three questions through configured commands that print the
draft contract's answer. That contract's schema carries the watcher's name,
and koto may not name it.

Key assumptions:

- A workspace's configuration can carry a short script per question.

#### Chosen: four neutral koto commands and a workspace-owned adapter

`koto session mode set` and `koto session mode get` join the existing
`koto session` group beside `koto session anchor`. `koto decisions waiting`
and `koto decisions closed` join `koto decisions` beside `koto decisions
open`. Each takes a runner id and prints one JSON object with `"v": 1`, as
every koto read does, and each refuses with exit 2 or fails with exit 3 using
koto's usual error object. A short adapter script, owned by the workspace and
named in its configuration, reads the contract's request, calls one koto
command, and maps its output to the contract's answer, as the PRD's R8 table
says. koto ships no adapter and its help never describes one.

#### Alternatives Considered

- **One koto command that speaks the contract directly.** Rejected: it names
  the watcher's schema inside koto and ties koto's releases to the contract's.
- **New flags on `koto decisions open`.** Rejected: `open` lists the whole
  store in its own shape; a per-session read with a different cost model in
  the same command would be hard to bound and hard to document.
- **A general hook protocol in koto.** Rejected: more surface than four
  commands need.

### Decision 4: Final say, a niwa-side switch, and the answered wake

Resolved inline.

The draft contract makes every answer additive: a command can only hold a
session back. The PRD needs koto's mode answer to replace niwa's record in a
workspace that asks for it, a mode change made through niwa to reach koto
first, and a session woken with a message that says its question was
answered. All of this is niwa's to build; this design states the contract
changes, and they go to niwa's contract owner.

Key assumptions:

- niwa's contract owner accepts the changes. Until then koto's commands work
  on their own and only the niwa-side criteria wait.
- An answered wake counts against niwa's attempt and daily limits like any
  other wake; that stays niwa's call.

#### Chosen: opt-in final say, a pre-record command, and niwa's own pass

1. **Opt-in final say on `mode`.** A `final` setting on the contract's
   `[session.answers.mode]` table, off by default. With it on, niwa runs its
   decision for the session with the mode taken as auto, and asks `mode` only
   when that decision would act; the answer then replaces niwa's record for
   the pass, so an `interactive` answer leaves the session standing and an
   `auto` answer lets it act. The same holds at niwa's re-read just before it
   acts.
2. **niwa's record as the starting value.** The `mode` request carries niwa's
   recorded mode, who set it and when; the adapter passes them to `koto
   session mode get` as the starting value.
3. **Shown every pass.** With final say on, niwa also asks `mode` once per
   pass for each dispatched session it shows, and its view shows the last
   answer naming the configured command as the source. One answer per session
   per pass serves both uses.
4. **An answered qualifier.** A closed `because: answered` on a
   `reason-gone` answer of `gone`, which niwa maps to a second fixed message
   of its own holding the PRD's three statements.
5. **A pre-record command.** A configured command niwa runs before it records
   a mode change, which calls `koto session mode set`; when it fails, or final
   say is on and none is configured, niwa refuses the change.

niwa's observer pass delivers the wake, as it already does for any session it
gets moving; koto rings nothing new.

#### Alternatives Considered

- **Final say by default.** Rejected: it changes the meaning of every workspace
  that configured `mode` for additive use.
- **koto waking the session itself when the answer lands.** Rejected: it
  reaches only sessions koto drives, can't stop or decline the standing
  dialog, and would race niwa's pass.
- **The adapter returning free text for the wake.** Rejected: command output
  would reach the session, which the PRD forbids.
- **niwa reading koto's mode record directly.** Rejected: niwa doesn't read
  koto's store.

## Decision Outcome

koto keeps each session's mode as a host-local key on its anchor and reads it
by walking the anchor chain backward. Questions are found from the same chain,
through the holds pointers to the sessions that raised them and the bounded
index koto already uses for single-question reads, so all three reads cost
what the chain and its questions cost, not what the store holds. Four neutral
commands expose the record and the reads as versioned JSON. A workspace-owned
adapter turns them into the contract's answers, so the watcher's name never
enters koto. On niwa's side, an opt-in final-say setting lets koto's mode
answer replace niwa's record, niwa's record becomes the starting value, a
pre-record command carries a niwa-side switch to koto, and an answered
qualifier selects a second fixed wake message that niwa's own pass delivers.

The pieces meet at the runner id. The mode record, the question reads and the
starting value all key on it, and the chain walk is shared code. That keeps
the record and the questions consistent across a `/clear`: a question raised
before it and a mode set before it both read under the new id.

Five contract changes go to niwa's contract owner rather than into the niwa
pull request: the opt-in `final` setting with `mode` asked before niwa's
`interactive` row (item 1), the starting value in the `mode` request (item 2),
`mode` asked and shown every pass under final say (item 3), the `because:
answered` qualifier and its fixed message (item 4), and the pre-record command
(item 5). Without them koto's side still works and is fully testable; the
watcher just keeps treating every answer as additive.

## Solution Architecture

### Overview

Three new koto modules, each with one job, and a short list of edits.
`session::mode` owns the record: the key, the lock, the chain walk, and the
starting-value rule. `decisions::session_reads` owns the two question reads,
built on the chain walk and the bounded index. The CLI adds `session mode`
and two `decisions` subcommands, which print the PRD's output objects. The
neutrality cleanup removes the one help mention of niwa.

### Components

- **`src/session/mode.rs`** (new). The record type (`mode`, `set_by`, `label`,
  `set_at`), validation of each field, using `anchor_chain::chain`, `get(runner_id,
  start)` and `set(runner_id, record)`. Writes go through the same lock-and-
  rename helper `koto/anchor/authority` uses: the temporary file created
  exclusively, mode 0600, opened without following symlinks, then renamed.
  The lock is held across the read and write in `get` with a starting value
  and in `set`, and is waited on for at most five seconds; a wait that runs
  out exits 3 with `store_unreadable`.
- **`src/session/anchor_chain.rs`** (new). `chain(runner_id) -> Chain`, the
  anchor names from the asked id back to the start (at most 256), each with
  whether its header carries `holds_recorded`; shared by the mode record and
  the question reads. It reads links through the local `ChainSource` and
  checks every name it reads against koto's session-id grammar before using
  it as a path.
- **`src/decisions/read.rs`** (edit). `local_aimed_holders_many(base,
  targets) -> BTreeMap<String, Vec<String>>`: one listing of the sessions
  directory answering every target at once. `Index::bounded` gains a form
  that takes these holders instead of looking each target up.
- **`src/decisions/prompt.rs`** (edit). `find_record` and `read_call` become
  `pub(crate)` so the waiting read can find a call.
- **`src/host_env.rs`** (edit). The own-session id and a
  `latest_prompt_is_person(path)` check on origin labels and times, beside the
  existing agent-session test. `session::mode` finds the transcript through
  `decisions::prompt::find_record`; that one call is the only edge from
  `session` into `decisions`, and it reads a file koto already locates for the
  prompt check.
- **`src/decisions/session_reads.rs`** (new). `raisers(chain)` reads each
  anchor's `koto/holds/` pointers; `waiting(runner_id, call)` and
  `closed(runner_id, since, identity)` build `Index::bounded` over the raisers
  and classify with the existing lifecycle rule. A chain with an anchor that
  doesn't record its holds takes the full-scan path instead (Decision 2). `waiting` with a call id finds
  the call through `find_record` and `read_call` and matches koto's tag for
  each open question against the call's input.
- **`src/cli/session_mode.rs`** (new) and two subcommands in
  `src/cli/decisions.rs`. Parse, call the modules, print one object; map
  errors to `no_anchor`, `invalid_value`, `person_turn_required`, `other_session` (exit 2) and `store_unreadable`
  (exit 3).
- **Edits.** `src/cli/session_anchor.rs` drops "niwa" from the help of `koto
  session anchor correct`. A test walks every help text and every output and
  error this feature adds for the word. The koto-skills plugin documents the
  four commands in koto-user.

### Key Interfaces

```text
koto session mode set <runner-id> --mode auto|interactive --by person|agent --label <label>
koto session mode get <runner-id> [--start-mode <m> --start-by <who> --start-at <rfc3339>]
koto decisions waiting <runner-id> [--call <call-id>]
koto decisions closed <runner-id> [--since <rfc3339>] [--question <identity>]
```

Outputs (fields fixed by the PRD):

```json
{"v":1,"runner_id":"S","recorded":true,"source":"koto","mode":"interactive",
 "set_by":"person","label":"test:cli","set_at":"2026-12-12T03:04:05.678Z"}
{"v":1,"runner_id":"S","anchored":true,"questions":[{"identity":"wf-1/000000000007"}],
 "asked_by_dialog":"wf-1/000000000007"}
{"v":1,"runner_id":"S","anchored":true,"closed":[{"identity":"wf-1/000000000007",
 "closed_at":"2026-12-12T03:10:00.000Z","how":"answered-here"}],"question":"closed"}
```

`koto session mode set` prints the same object `get` prints for the record
it wrote. For a runner id with no anchor, `waiting` and `closed` print
`"anchored": false` with an empty list and exit 0. `closed_at` is the time
the closing entry (answer, withdrawal or moot) was written; `--since` is
inclusive. Given `--question`, `question` is `unknown` when no raiser in the
chain holds a decision with that identity. A legacy anchor is one whose header
lacks `holds_recorded`. `source` is `koto` or `caller`. `--start-*` flags come together or
not at all. `asked_by_dialog` appears only
with `--call`, and `question` only with `--question`.

### Data Flow

A person switches a session to interactive through koto: `koto session mode
set S --mode interactive --by person --label <route>` takes the anchor lock,
writes the record, and returns. On the watcher's next pass, final say on, the
watcher's decision would act, so it asks `mode`; the adapter runs `koto
session mode get S` with niwa's record as the starting value, gets
`interactive`, and answers it. The watcher leaves the dialog standing and
shows koto's answer as the source.

An auto session asks the owner a question: the agent raises it in a workflow
session the anchor holds, and the question dialog shows its tag. The watcher
asks `leave-standing`; the adapter runs `koto decisions waiting S --call C`,
gets the question's identity in `asked_by_dialog`, and answers `leave` with
that identity as the reason. When the owner answers on this host, koto writes
the answer and its verified-here line. On the next pass the watcher asks
`reason-gone` with that reason; the adapter runs `koto decisions closed S
--question <identity>`, gets `answered-here`, and answers `gone` with
`because: answered`. The watcher gets the session moving with its fixed
answered message.

## Implementation Approach

### Phase 1: The mode record and the bench harness

`session::mode` with its validation, chain walk and lock, and `koto session
mode set` and `get` with every refusal and their exit-3 paths. A bench
harness that seeds 5,000 sessions with anchors, holds and aimed records, and
a counter on session directories opened and paths checked, land here so every
later phase is measured as it's built. Tests cover the PRD's mode criteria:
round trip, refusals, races behind a barrier, the starting-value rules, the
chain cases, a fresh-process read after a set, and no "niwa" in anything the
two commands print. The help mention in `koto session anchor correct` is
removed here too. The phase ends with a spike: the holders listing run against
the seeded store, so the biggest cost risk is measured before the reads are
built on it.

### Phase 2: The question reads

`decisions::session_reads`, the batch holders lookup, and `koto decisions
waiting` and `koto decisions closed`, with the legacy full-scan path. Tests
cover the open, tagged-dialog, closed, boundary-time, unknown, legacy-chain,
second-host and hand-copied cases, using a second koto root with its own host
id and a shared test bucket, plus each read's exit-3 path and the word check.
The bench runs each read against the two-second threshold with the counter as
the primary check; if the holders lookup misses, the reserve answer index is
built here, before anything downstream depends on the reads.

### Phase 3: The neutrality check and the skills

Add the test that walks every help text, and document the four commands in the koto-user skill,
with the adapter guidance from Security Considerations, and its evals.

The five contract changes are niwa's work and aren't phases here; the plan
records them as an outside dependency of the niwa-side criteria.

## Security Considerations

**Trust boundary.** koto protects a session's record and questions from
callers that go through koto's commands, including an agent running them. It
doesn't protect them from a process running as the same user that writes the
user's files directly: such a process can edit an anchor, a link, a holds
pointer or the `koto-verified-here` file, and it can read `host-id`. That
boundary is the one koto already has for every session it keeps, and this
design doesn't move it. What it does change is the stakes, since under final
say koto's record decides whether a dialog is dismissed. That goes to niwa's
contract owner with the five changes: a workspace that turns final say on
trusts every same-user process on the host, including the harness transcripts
koto checks a person turn against.

**Values read back from disk.** Link targets, holds pointers and names in
aimed records are read from files that a pull can bring from the bucket, so
they're validated like command input before they become paths: a value that
fails koto's session-id grammar ends the read with exit 3, and a pointer
under another workspace prefix is refused, as `ChainSource` already does. The
mode key isn't in the manifest, so neither a pull nor an import carries it; a
test checks that an imported anchor arrives without one. A hand-copied anchor
with a stray mode file is the same-user case above.

**A forced slow path.** A chain with a legacy anchor takes the full scan. The
scan has a deadline of five seconds; past it the read exits 3 with
`store_unreadable`, and the watcher leaves the session alone, which is the
safe outcome.

**A decoy tag.** An agent writes its own dialog's input, so it can put a
question's tag into an unrelated dialog and have it read as asking that
question. That keeps the dialog standing longer, which only delays the
watcher; it can't make a dialog get dismissed.

**Inputs.** The commands take a runner id, a label, a time, a call id and a
question identity from their caller, often an adapter passing values from a
watcher's request. Each is validated before use: runner ids and session names
against koto's session-id grammar before they become paths, labels against
the PRD's character set and length, times as RFC 3339, identities as `<session
id>/<decision id>` with both parts checked. A value that fails is refused with
exit 2 and touches nothing. The call id is only compared with ids in the
runner's transcript, never joined onto a path, and the transcript is found and
read through the existing `find_record` and `read_call`, which apply the same
id checks and read bounds the prompt check relies on today.

**Attribution through koto's commands.** An agent could run `koto session
mode set --by person` to switch its own session to auto and get its dialogs
dismissed with nobody watching, and under final say that would get around the
watcher's rule that an agent may switch its own session to interactive only
in a turn a person typed (to auto it may switch in any turn). koto closes this at the source, under the PRD's R2a. Inside
an agent session, by koto's existing test for one (an id-shaped
`CLAUDE_CODE_SESSION_ID` or a `KOTO_ANCHOR`), `set --by person` is accepted
only when it targets that session's own chain and the latest prompt in the
session's transcript, found by `find_record`, is labelled a person's.
Otherwise it's refused with exit 2 and code `person_turn_required`, and
nothing is written. The rule matches the watcher's in-session check on origin
labels: a missing, unreadable, over-8-MiB or non-Claude transcript, or a
latest prompt that is a task notification, a message from another session or
a self-wake, is refused. It reads labels and times, never message text. Run
outside any agent session, `--by person` is taken as given, since that is a
person at a shell. `--by agent` is never refused.

The labels are the harness's own, read the way the watcher reads them:

| Transcript entry | Reads as |
|------------------|----------|
| `type` `user`, not `isSidechain`, `turnOrigin` `human` (or, with no `turnOrigin`, `origin.kind` `human`) | a person's prompt |
| `turnOrigin` `scheduled` | a self-wake |
| `turnOrigin` `peer` | a message from another session |
| `turnOrigin` `task_notification` | a task notification |
| `turnOrigin` `system` or `sdk` | the harness's own prompt |
| a `user` entry with no `turnOrigin`, `promptSource` or `origin.kind` | a tool result, never a prompt |

The latest prompt is the last `user` entry that carries a label. It counts as
a person's only when its `timestamp` parses as RFC 3339 and no earlier labelled
entry is dated after it; otherwise the turn is in doubt and the set is refused.
The session's own id is `CLAUDE_CODE_SESSION_ID` when it is id-shaped, else
the runner id `KOTO_ANCHOR` names, and both set and different is a refusal.
Its own chain is that id and every id before it in its line of anchors.

Inside an agent session, a set of either setter on a runner id outside the
session's own chain is refused with exit 2 and `other_session`, matching the
watcher's rule that a session changes only its own mode. So an agent can't
set another session to auto.

An agent switching its own session to `auto` with `--by agent` goes through,
recorded as the agent's, and replaces a person's earlier `interactive` record
on that session. That is deliberate: it's the watcher's existing rule
that an agent may switch its own session to auto in any turn, and the record
says who did it. Under final say a dialog in a session the agent set to auto
can then be acted on with nobody watching, exactly as it can today through the
watcher's own command; whether that should change is the contract owner's
call.

Two gaps remain and go to the contract owner. An agent can strip both
variables from a command's environment and land in the outside-a-session
branch; that is the same-user boundary, since such an agent can as easily
write the anchor's file. And koto can't tell a prompt the watcher delivered (a
retask or a continuation) from one a person typed without the watcher's own
records, which koto doesn't read; the watcher's pre-record path already
checks that before it calls koto. Two further
mitigations stand: a starting value is always recorded as `starting-value`,
never as the setter it names, so only a checked `set` records `person`. An
agent's first `get` with a starting value can still win the create-once
record; under the PRD's final-say rule koto's record stands, so whether the
watcher should rank a `starting-value` record below its own goes to the
contract owner as a proposal, not a rule here.

Recording what koto can verify, an agent setter, and leaving the adapter to
rank it below niwa's record was weighed and not taken: it would leave the
forged switch on record for any reader that doesn't rank, and it would make
koto's answer lose to the watcher's exactly where final say is meant to
apply. What
remains is a same-user process that forges the transcript itself, which is the
trust boundary above.

**An agent closing its own question.** An agent can withdraw its question or
mark it moot. That reads `closed`, and the watcher treats its dialog like any
other: the agent has chosen to stop waiting, which it could equally do by not
asking. A legacy chain, whose anchors don't record their holds, takes the full
scan, so its questions are found and still shield their dialogs.

**Files and locks.** The record is written to an exclusively created, 0600
temporary file opened without following symlinks, then renamed into place.
The anchor lock is an advisory `flock` released when its holder exits, and a
waiter gives up after five seconds with exit 3, so a process holding the lock
can delay a read but not wedge it, and a delayed read fails safe.

**Commands niwa runs.** The adapter and the pre-record command are programs
the workspace configures and niwa runs, so the workspace configuration is
something niwa trusts to run code; that is the draft contract's existing
model, not something koto adds. The koto-user skill tells adapter authors to
pass every value as a separate argument after `--`, never through a shell
string, and to treat koto's output as data.

**Network and data.** The reads and the record use the local store only: the
mode key is never synced, and the question reads use the local backend with no
pull and no bucket listing. The record holds a mode, a setter word, a caller
label and a time. No string a koto command prints reaches the session: the
wake text is niwa's fixed message, chosen by a closed qualifier. koto adds no
dependency and downloads nothing.

## Consequences

### Positive

- A person or a skill can set a session's mode in koto, and a watcher that
  opts in follows it by its next pass.
- A session waiting on its own question to a person is left alone and woken
  with a message that says why.
- The question reads start from one session and stay cheap as the store grows,
  and they classify a question the same way every other koto read does.
- koto stays neutral; the contract lives in the workspace's configuration.

### Negative

- The mode doesn't follow a session to another host; a session moved between
  hosts starts from the starting value there.
- Questions in a chain with a legacy anchor cost a full scan to read.
- The niwa-side half depends on five contract changes koto can't make.
- The holders lookup still lists the sessions directory once per read;
  it opens no session, but it isn't free.

### Mitigations

- The starting value means a session on a new host begins from niwa's record,
  not from nothing.
- The legacy scan is correct, only slower, and it shrinks as old anchors
  close.
- koto's commands are useful and tested on their own, so the koto half can
  land before the contract changes.
- The bench gates the holders lookup. If it misses, the fallback is a
  host-local pointer written beside each aimed record when it lands, which
  would need its own design pass before it's built.
