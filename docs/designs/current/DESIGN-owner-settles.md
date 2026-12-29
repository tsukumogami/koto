---
schema: design/v1
status: Current
problem: |
  koto writes a person's answer only through `koto decisions answer`, which
  demands harness evidence (a question-tool prompt or a typed turn) and
  signs the answer with the machine key; every read that counts a person's
  answer checks that evidence. A program acting for the owner has none, so
  it can't close a need waiting on a person, and nothing in the record or
  the reads tells an owner's act through a program from an agent's.
decision: |
  A program settles with `koto decisions answer <raiser> <id> --by
  person:<handle> --program <name> --option <label>`. koto refuses the call
  if it carries an agent signal (a harness session id or a known anchor),
  then writes an unsigned `answered` answer with surface `program` and the
  program's name into the raiser's own session under the need's
  typed-question marker, and adds a line to this host's verified-here note.
  One counting predicate admits it wherever a verified person answer
  counts, on the recording host only; a separate settled-by value makes
  every read report it as `person-program` with reading `program`. An
  agent's own settle by option keeps the session decider and reads as
  `session`.
rationale: |
  Every requirement is met by mechanisms koto already has: the answer
  handler's marker and the raiser's lock keep one settlement per need, the
  person-answer hold keeps the raiser, the host note already means "this
  machine checked this answer", and a new value in an existing field reads
  on older koto as an uncounted answer, so the need stays open there.
  Splitting counting from reporting lets the owner's act through a program
  pass every gate without ever reading as verified evidence. The two
  signals follow the owner's ruling for simplicity over strength; signing
  and cross-machine reach were left out because they need keys or trust
  entries the no-setup requirement rules out.
upstream: docs/prds/PRD-owner-settles.md
decision_provenance: inline-resolved
---

# DESIGN: Owner settles a need through a program

## Status

Current

## Context and Problem Statement

A need waiting on the owner is an escalation whose recipient is
`person:<handle>`. Typed needs (koto pull request 997, not yet merged) gives
it a kind (ask, action, check, review), a closed list of options, each with
a meaning (`confirmed`, `declined`, `overturned`, `done`), and the run read
`koto decisions raised <session>` that reports, need by need, the decider
and the reading of whoever settled it. That design defers two things to
this one: the route a program acting for the owner uses to settle, and the
record of who settled.

Today exactly one command records a person's answer: `koto decisions answer
<raiser> <id> --in <session> --by person:<handle>`, with either `--prompt`
(the harness call that put the question to the person) or `--typed` (the
person's own turn). koto checks the cited evidence against the harness
session's transcript on the machine, refuses an unattended `--typed`, signs
the answer with the machine's Ed25519 key under the
`koto-answer-attestation` domains, and writes it into the aimed area of the
`--in` session, which must exist and, for an `answered` answer, must not
be the asker (the raiser's own `settled` or `withdrawn` is written in the
raiser). The decider it
records is `Person{handle, surface: "terminal", link, entering}`, where
`entering` names the session, harness identifier and anchor koto observed.

Every read that decides whether a person's answer counts goes through one
predicate in the reader crate, `verified_person`, which requires an
`answered` answer with a prompt and a person handle, and then either a valid
attestation or this host's note that the evidence checked out. The closing
rule, `judge_closing`, uses it: a need waiting on a person closes only on a
verified person's answer, or on the raiser's own `settled` or `withdrawn`.
The raiser's settle is allowed only for a need whose `need` is `decision`,
with a basis citing a verified person's answer to another need with the
same label. Only an `answered` outcome rings the raiser's wake.

So the technical problem has four parts:

1. **A write path with no harness evidence.** A program, running with no
   agent session around it, must write an answer that closes a need waiting
   on a person (the PRD's R1 to R6). It has no prompt to cite, so it can't
   use the evidence check, and it may run on a machine where no key exists
   yet (R14: nothing to set up).
2. **Telling it apart from an agent's call.** The same command, called from
   an agent's shell, must be refused, using the signals koto already reads
   to place a decision in an agent session: a harness session identifier
   that passes the driver rule (1 to 128 characters from
   `A-Z a-z 0-9 . _ : -`) and a `KOTO_ANCHOR` naming an anchor the store
   holds (R8). Both are caller-controlled; the owner chose simplicity over
   strength, so the check need only stop an agent that doesn't hide them.
3. **Reads that count it without calling it evidence.** `verified_person`
   must admit the new answer for closing, owner gating, the limit of twenty
   and as a settle basis (R5), while every read reports it as
   `person-program` with reading `program`, never as `person` with reading
   `verified` (R7). An older koto must read it as not counting (R11).
4. **An agent's settle by option, at a bounded cost.** A raiser's own settle
   gains an option and its meaning, reads as the session's, and is one call
   with output at most 4 KiB, within 2 seconds on a 100-session store and 5
   seconds on the 1,000-session cost store (R9, R12).

The PRD leaves three questions to this design: the exact form of the rule
that tells a program's call from an agent's, the session the settlement is
recorded in, and whether a settlement on one machine reaches a raiser on
another. This design settles the first two and names the third.

The code affected sits in `src/cli/decisions.rs` (the answer handler and
its flags), `src/decisions/decider.rs` (observation and the decider
resolution), `src/decisions/attest.rs` (signing), the reader crate's
`decisions/decider.rs`, `decisions/questions.rs` and `decisions/body.rs`
(the decider shape, the counting predicate and the closing rule), and the
reads built on them.

## Decision Drivers

- **No knowledge of any caller (R10).** koto reads no file, variable or
  record of niwa, a desktop app or any other program. The route is one koto
  command; the program's name is opaque text it hands over.
- **Counts as the owner's answer, reads as a program's (R5, R7).** One
  predicate decides counting; a separate value decides what reads report.
  Changing what counts must not change what reads as verified.
- **Older koto degrades to "open" (R11).** No new decision kind or decider
  kind, which an older reader would mark unreadable. A new value inside an
  existing free-text field is safe.
- **One settlement per need (R6).** The existing write already serializes
  answers to one question; the design must not add a second write path
  that races it.
- **Nothing to set up (R14), either backend.** No new key, trust entry or
  configuration on one machine; the cloud backend stores the same entry.
- **Simplicity over strength.** The owner ruled that proof of who settled
  is simple: a caller without agent signals is trusted as the owner.
- **Bounded agent cost (R12, R13).** One invocation, small fixed output,
  no new scan beyond what the answer and settle commands already do.
- **Builds on typed needs as drafted.** Options, meanings, `need` values
  and the run read come from pull request 997's design; anything that
  changes there before it lands is re-checked here.

## Considered Options

### Decision 1: Where the settlement is recorded, its shape, how reads count it, and its reach

Delegated to /decision.

A person's answer today lives in the aimed area of the `--in` session,
which must exist and is never the asker for an `answered` answer, and
counts only through
`verified_person`. Research found that reads find an answer by the
raiser's id in whichever session holds it, the raiser included, so the
location doesn't change whether a read finds it. It does decide three
other things: which lock serializes competing settles, which session the
person-answer prune hold keeps, and whether another machine can see it
(under the cloud backend a read takes holders that are local sessions on
the reading host). `Decider` has no `deny_unknown_fields` and `surface` is
checked only at write, so an extra optional field in `Person` and
`surface: "program"` both parse on older koto, which then rejects the entry
for its missing prompt and reads the need as open.

Key assumptions:

- Typed needs lands as drafted: options with meanings on the escalate
  subject, and an answer copies `option` and `meaning`.
- The program runs on the machine holding the raiser's store, the only
  case the PRD requires.
- The raiser's manifest lock is taken per write, not held for a whole
  tick, so the 2-second bound is a release-test assertion rather than a
  location factor.

#### Chosen: The raiser's own session, an unsigned person answer with surface `program`, counted on the recording host only

The settlement goes into the aimed area of the raiser's own session, or of
the newest session continuing it when a supersede has fenced the raiser,
where the raiser's own `settled` and `withdrawn` already go. The rule that
an `answered` answer is never recorded in the asker's session is relaxed
for this route. (A person's prompt or typed answer may be recorded there
too since, when the asker is an anchor.) The entry
is an `answer` with outcome `answered`, aimed at the need, carrying the
option label, the meaning copied from the need, the time koto took, and
decider `Person{handle, surface: "program", program: "<name>", link: none,
entering}`. `program` is a new optional field inside `Person`. There is no
prompt and no attestation: no new decision kind, decider kind or
attestation domain, and nothing is signed.

The write appends a line to the existing `koto-verified-here` note, in the
sealed format the prompt route already uses, before publishing the entry;
a crash between the two leaves the need open. One counting predicate
replaces `verified_person` at every counting site and admits either a
verified prompt answer, as today, or a program answer this host's note
lists. A separate settled-by value drives what reads report. Reach is the
recording machine only: another machine that syncs the raiser reads the
entry as `person-program`, not counted, and the need as open.

This is the only location where every requirement works through
mechanisms koto already has: the raiser's lock serializes the program
route and the raiser's settle, the person-answer hold keeps the raiser
because the raiser holds the answer (R5), and the program needs no session
of its own (R1, R10, R14). Counting only on the recording host matches how
koto already treats an unsigned prompt answer, so the weaker proof never
counts on more hosts than the stronger one. Signing buys no reach, because
a fresh home has no key and checking another machine's signature needs a
trust entry, which R14 rules out.

#### Alternatives Considered

- **The raiser's session, counted wherever read.** Same location and shape,
  but any koto that syncs the raiser counts it. Rejected: an unsigned
  program answer would count on more hosts than an unsigned prompt answer,
  and host-bound counting costs one line in an existing note.
- **A session or anchor the program names with `--in`.** Keeps the
  never-the-asker rule whole. Rejected: a desktop app or a script has no
  session to name without knowing koto's layout, it would need a new hold
  to keep the raiser through cleanup, and it reaches no other machine.
- **A per-person owner session koto creates on first use, optionally
  signed.** One place lists a person's program settlements. Rejected: a new
  kind of session that is never pruned and grows without bound, name
  collisions in a shared cloud bucket, a new raiser hold, and signing that
  buys nothing on one machine. A per-person view can come later as a
  filter over the handle and program name the chosen record keeps.

### Decision 2: The rule that tells a program's call from an agent's

Delegated to /decision.

`Observed::from_env` in `src/decisions/decider.rs` already computes the
two signals the PRD fixes: the harness signal (`CLAUDE_CODE_SESSION_ID`
passing the driver rule) and the anchor signal (`KOTO_ANCHOR` naming an
anchor the store holds). Claude Code sets the session id in every
subprocess it starts, so every agent shell call carries it. koto also
reads `KOTO_AGENT_ID` and `KOTO_RUN_MODE`, which the koto-skills
PreToolUse hook prefixes only onto calls that already carry the session id.

Key assumptions:

- Claude Code keeps setting `CLAUDE_CODE_SESSION_ID` in the subprocesses
  it starts; if it stops, the anchor signal remains where koto-skills is
  installed.

#### Chosen: The two PRD signals, through one shared agent-caller test

The program route refuses when `Observed::from_env` yields a harness signal
or an anchor signal, and reads nothing else for this check. A helper on
`Observed` names the first signal present, harness then anchor;
the existing `decider_missing` check uses the same helper, so
koto keeps one definition of "this call comes from an agent session". The
check runs before arguments are validated, before any lock and before any
write. The refusal goes through the existing `refuse()`: code
`invalid_decision`, exit 2, `field` set to `harness` or `anchor`, nothing
written, the need left open. Its message names the two routes an agent may
use (a person's answer through a prompt or typed turn, and the raiser's
own settle by option with an accepted basis) and does not name the
environment variable or suggest unsetting it.

When no signal is present the decider's `Entering` is written in its
existing shape with all three values empty. The program branch builds it
directly rather than through `resolve()`, which would fill `session` with
the recording session's name: the caller has no session, and the raiser
the answer is recorded in is already named by where it sits. Those fields have no serde default in the
reader crate, so leaving them out would stop the previous release parsing
the entry (R11); written empty, they say exactly "a caller without agent
signals".

The two signals catch every agent that doesn't hide itself, which is what
the owner's ruling for simplicity over strength asks; each extra marker
helps only against an agent deliberately clearing variables, the case the
CLI guide disclaims (R15).

#### Alternatives Considered

- **Also refuse on koto's hook markers (`KOTO_AGENT_ID`, `KOTO_RUN_MODE`).**
  Rejected: they appear only on calls already carrying the harness signal,
  depend on the hook and on the command's shape, and naming them defeats
  them; `KOTO_RUN_MODE` would wrongly refuse a person's script that sets
  it. `KOTO_AGENT_ID` is the first candidate to add if clearing the two
  variables shows up in practice, as a third field `agent`, with no record
  change.
- **Also refuse on harness markers koto doesn't own (`CLAUDECODE`,
  `CLAUDE_CODE_SESSION_ATTENDED`).** Rejected: a new harness dependency, a
  risk of refusing the owner in an IDE terminal, and no coverage beyond the
  session id.
- **Require an explicit declaration flag as well.** Rejected: an agent can
  pass a flag as easily as a program, so it changes no outcome. The
  `--program` flag with its required name already puts the intent on
  record.

### Decision 3: The program route's command surface

Resolved inline.

#### Chosen: A `--program <name>` flag on `koto decisions answer`

The program route is `koto decisions answer <raiser> <id> --by
person:<handle> --program <name> --option <label>`. The answer handler
already owns the `typed-question` marker it takes for a typed answer
(this route and the raiser's settle take it too), the closed-need refusal,
the option check, the ring of the raiser and its
newest successor (R5), and the refusal codes for a missing argument or
unknown id (R1). `--program` conflicts with `--prompt`, `--typed`, `--in`,
`--text` and `--outcome`, and `--in`, which is `required = true` today,
becomes `required_unless_present = "program"`; `--option`, which today
requires `--typed`, now requires `--typed` or `--program`. An older koto rejects the unknown flag
as a usage error and writes nothing.

One settlement per need (R6) also needs a rule across routes. Today a
person's later answer replaces an earlier one and skips the closed-need
refusal. For a need that carries options, the handler refuses a prompt or
typed answer as closed once a settlement counts on this host, the same
refusal a session's answer gets. Plain questions, which carry no options,
keep the replacement rule. A repeat of the program call after it succeeded
gets the same refusal, so a program that crashed after the write and
retries learns the need is already settled, and `koto decisions raised`
shows by whom.

#### Alternatives Considered

- **A new subcommand (`koto owner settle`).** Cleaner help for a program
  author, but a second write path into the same aimed area would need its
  own marker and race handling to keep R6, and a second copy of the option
  and ring logic.
- **Let a later prompt answer replace a program settlement.** Keeps the
  prompt route unchanged, but two settlements of one need would both
  stand on record and the option could change after the raiser acted on
  it, which R6 rules out.
- **A `program` value for the shared `--surface` flag.** `--surface`
  belongs to the decider flags several commands share; opening it would let
  `koto decisions record` write a `program` surface with none of this
  route's checks.

### Decision 4: An agent's settle by option, and its cost bound

Resolved inline.

#### Chosen: `--option` on the raiser's settle, copied into the same fields; bounds asserted in the existing cost suite

The raiser's settle, `koto decisions answer <raiser> <id> --in <raiser>
--outcome settled --basis <session>:<id>`, accepts `--option <label>`. It
reuses the option check and the meaning copy typed needs builds for
answers, so `koto decisions raised` reports option and meaning from one
pair of fields whoever settled. The decider stays the session decider koto
resolves today, so the settled-by value is `session` (R9). The settle rule
is unchanged except that a counted program answer is now an acceptable
basis, since it counts as the person's (R5). The settle, which takes no
marker today, takes the same `typed-question <identity>` marker as the
program route, in the same order, so the two can't both land (R6).

The cost bound needs no new mechanism. The settle is already one
invocation printing one JSON object of a few hundred bytes. The release
suite's `retention-cost` entry runs `tests/questions_cost.rs` alone on the
release runner in a release build. Two cases join it: a 100-session store
in two trees with 200 open needs, where three consecutive settles
each finish within 2 seconds, and the existing 1,000-session store, where
one settle finishes within 5 seconds; both check standard output is at
most 4 KiB, and the same cases time the program route (R12, R13).

#### Alternatives Considered

- **A separate settle-by-option command.** Duplicates the settle rule.
- **Bounding cost in tokens.** Tokens depend on the model; output bytes
  bound what the agent reads and are checkable in a test, and run time
  bounds the rest.

### Decision 5: How the program's name is checked

Resolved inline. This was an implicit choice found while writing the
architecture.

#### Chosen: The label check typed needs applies to option labels, with a 128-byte cap

The name is 1 to 128 bytes of UTF-8 holding no C0 or C1 control
character, no bidirectional override and no zero-width character (R4),
which is the character rule typed needs applies to option labels, reused
rather than restated. The name check also refuses the line and paragraph
separators (U+2028, U+2029), Unicode tag characters and a name that is all
whitespace, where the label rule doesn't already. A failing name is
refused on field `program`. The name is self-asserted: reads show it as a
label the caller chose, never as proof of which program called.

#### Alternatives Considered

- **Accept any text and escape it on output.** Every read would have to
  escape it, and an agent reading a raw store would still see the bytes.
- **A slug pattern (`[a-z0-9-]+`).** Too narrow for names a person picks,
  such as an app's display name.

## Decision Outcome

A program acting for the owner settles a need with one command, `koto
decisions answer <raiser> <id> --by person:<handle> --program <name>
--option <label>`. koto first refuses the call if it carries either agent
signal. Otherwise it checks the need is open, waits on that handle and
offers that label, takes the need's `typed-question` marker and the
raiser's lock, appends a line to this host's `koto-verified-here` note, and
writes an `answered` answer into the aimed area of the raiser (or its
newest successor past a supersede fence) with decider
`Person{surface: "program", program: <name>}`, the label and its meaning.
It rings the raiser and its newest successor.

Reads then split counting from reporting. One predicate decides whether a
person's answer counts: a prompt answer verified as today, or a program
answer this host's note lists. Everything that closes a need, holds the
open-question gate, gates the owner, counts toward the limit of twenty,
keeps the raiser through cleanup or serves as a settle basis uses that
predicate. A separate settled-by value decides what every read reports:
`person` with reading `verified` for a prompt or typed answer this host
confirms, or `remote` for one it can't, `person-program` with reading `program` and the program's name for
a program answer, `session` for a session's answer or settle. An agent's
own settle by option writes the same option and meaning fields under the
session decider, so the run read shows `session` beside the option, and an
agent that calls the program route is refused before anything is read.

The pieces fit because they reuse what koto already has. The raiser's
lock and the typed-question marker already serialize writes to one need;
the person-answer hold already keeps whichever session holds a counted
person answer; the host note already says "this machine checked this
answer"; and a new value in an existing free-text field degrades safely on
an older reader, which sees an answer with no prompt and reads the need as
open.

The three questions the PRD left open: the rule's form is settled
(Decision 2: the two signals, one shared test); the recording session is
settled (Decision 1: the raiser's own, or its newest successor); and
reach across machines is left open. A settlement counts on the machine
that recorded it, and another machine reads it as an uncounted
`person-program` entry. A later feature can add a signature without
changing the record's shape. Since koto#1319 a person's answer, through a
program too, is recorded only in the koto home where the raiser runs.

**Dependency on unmerged work.** This design builds on the typed-needs
design in koto pull request 997, which is not merged. It depends on these
parts of it: the escalate subject's `options` with `label` and `meaning`;
the answer copying `option` and `meaning`; the `typed-question
<identity>` marker; the `need` values; the run read `koto decisions
raised` with its per-need decider and reading; and the scoped read of open
needs. If any of these changes before 997 lands, the affected parts here
(the route's option check, the fields it writes, the marker it takes and
the run read's columns) are re-checked before work starts.

## Solution Architecture

### Overview

The feature adds one write branch to the answer handler, one field to the
person decider, one counting predicate in the reader crate, and one
settled-by value threaded through every read that reports a settlement.
Nothing new is stored outside the raiser's session and the host note that
already exists.

### Components

- **Agent-caller test** (`src/decisions/decider.rs`). A helper on
  `Observed`, `agent_signal() -> Option<&'static str>`, returns `harness`
  when the harness identifier passes the driver rule, else `anchor` when
  `KOTO_ANCHOR` names an anchor the store holds, else none. `resolve()`'s
  `decider_missing` check is rewritten on top of it.
- **Program branch of the answer handler** (`src/cli/decisions.rs`,
  `handle_answer`). With `--program`, the handler runs the agent-caller
  test first, then the name check (Decision 5), then the need checks:
  recipient is `person:<handle>` byte for byte, the need is open, it
  carries options, and the label is one of them byte for byte. It resolves
  the holder (the raiser, or its newest successor past a supersede fence),
  takes the need's `typed-question` marker and the holder's lock, re-checks
  that no person or person-program settlement exists, appends the host
  note, writes the answer, and calls `ring_asker`. The three sites that
  assume an `answered` answer never sits in the asker's session each get
  one change. The refusal at the top of the handler is skipped for this
  branch. `holds_of` records no hold of the holder on itself: the holder is
  kept by the person-answer hold the counted answer now gives it.
  `gone_question_answer` treats a person's answer recorded in the raiser as
  it treats a reversal the raiser records, which goes with the raiser.
- **Person decider field** (reader crate `decisions/decider.rs`).
  `Decider::Person` gains `program: Option<String>`, skipped when absent;
  `surface` takes the new value `program`, which only this branch writes.
- **Counting predicate** (reader crate `decisions/questions.rs`).
  `counts_as_person(index, backend, answer) -> bool` replaces
  `verified_person` at every counting site: `judge_closing`,
  `person_answer_held`, `settle_basis` and `verified_held`,
  `person_in_effect` and `person_winner`, and `gone_question_answer`. It
  admits a verified prompt answer as today, or an `answered` answer with
  `surface == "program"`, an option, no prompt, and a line for it in this
  host's note.
- **Settled-by value** (reader crate, with the CLI reads).
  `settled_by(entry) -> (&str, Option<&str>)` returns `person`,
  `person-program` or `session`, and the reading. Every read that reports a
  settlement calls it: the questions report in `koto next`, history's
  `reading()`, the entry JSON `koto decisions show` and `koto decisions
  list` print, the precedent and attempts reviews (which today hard-code
  `verified`), and the run read `koto decisions raised`. Several reads key
  on a prompt being present or on another helper rather than on
  `verified_person`, so a search for that name misses them; each is named
  here and switched too: the reader crate's session feed (`session_questions.rs` `in_effect`, which derives a reading only when a prompt is present, and its own `session_questions/standing.rs` `verified_in`), which is what a desktop client reads; `src/decisions/attest.rs` `person_verified` and its callers in `history.rs`, `questions.rs` and `fleet.rs`; `fleet.rs` `unverified_answers`, which skips any answer without a prompt; and `src/decisions/standing.rs` `entry_json`, which reads `verified` only when a prompt is present.
- **Settle by option** (`handle_answer`, settled branch). `--option` is
  accepted with `--outcome settled`; under the `typed-question` marker
  Phase 3 already makes the settle take, it checks the label, copies label
  and meaning, and keeps the session decider.
- **Answers after a counted settlement** (`handle_answer`, person branch).
  The closed-need refusal Decision 3 adds for needs with options.

### Key Interfaces

The program route:

```
koto decisions answer <raiser> <id> --by person:<handle> --program <name> --option <label>
```

Success prints the answer's id, the holder session, the option, the
meaning and `"settled_by": "person-program"`. Refusals use the existing
error object with exit 2: `field` is `harness` or `anchor` for an agent
caller, `program` for a bad name, `option` for a label the need doesn't
offer, `by` for a handle that doesn't match the recipient, and the closed,
withdrawn, unknown-session and unknown-question codes the handler already
uses. A repeat of a call that already succeeded is refused as closed on
field `id`.

The stored decider for a program answer:

```json
{"kind": "person", "handle": {"value": "<handle>", "source": "handed"},
 "surface": "program", "program": "<name>",
 "entering": {"session": {"value": "", "source": "observed"},
              "harness": {"value": "", "source": "observed"},
              "anchor": {"value": "", "source": "observed"}}}
```

What reads add to each settled need:

```json
{"settled_by": "person-program", "reading": "program", "program": "<name>",
 "option": "<label>", "meaning": "done"}
```

`koto decisions list --decider person` lists `person` and
`person-program` entries, each with its `settled_by`; `--decider session`
lists neither.

The raiser's settle by option:

```
koto decisions answer <raiser> <id> --in <raiser> --outcome settled --basis <session>:<id> --option <label>
```

### Data Flow

1. The program runs the command with neither agent signal set.
2. koto refuses at once if either signal is present; nothing is read or
   written.
3. koto reads the need from the raiser's store and checks recipient,
   state, options and label.
4. koto takes the `typed-question` marker, then the holder's lock, and
   re-checks that the need has no settlement.
5. koto computes the answer's body, appends a `<session id> <decision
   id> <seal>` line to the holder's `koto-verified-here` note (the same
   format the prompt route writes, the seal binding the line to this host,
   the session directory's name and the stored answer), then writes the
   answer into the holder's aimed area, then releases the lock and marker.
   The note sits outside everything sync carries, so under the cloud
   backend it stays on this host while the entry syncs.
6. koto rings the raiser's wake file and its newest successor's.
7. The raiser's next tick, or any read, finds the answer by the raiser's
   id; the counting predicate admits it on this host, so the need reads
   closed and settled by `person-program`.
8. On another machine that syncs the raiser, the note has no line for this
   host's copy, so the predicate rejects it: the need reads open, and the
   entry reads `person-program`, not counted.

## Implementation Approach

Every phase lands in koto, and none needs a change in another
repository. Phase 1 uses nothing from koto pull request 997 (typed needs)
and can start before it merges; phases 2 to 5 start after it merges.

### Phase 1: Agent-caller test and decider field

Add `Observed::agent_signal()` and rewrite the `decider_missing` check on it; add
`program: Option<String>` to `Decider::Person` with the surface value
`program`. Unit tests for every signal case in the PRD's R8 criteria, and
a fixture showing the previous release's reader parses an entry with the
new field.

Deliverables:
- `src/decisions/decider.rs`, reader crate `decisions/decider.rs`
- tests for the signal cases and the old-reader parse

### Phase 2: Counting predicate and settled-by value

Introduce `counts_as_person` and `settled_by` in the reader crate and
switch every counting and reporting site to them, with no new write path
yet. Existing tests must pass unchanged, which shows the split doesn't
move anything for prompt and typed answers; the `program` branch of each is
tested on hand-built store fixtures, since no command writes one yet.

Deliverables:
- reader crate `decisions/questions.rs`, `decisions/body.rs`
- `src/decisions/history.rs`, `src/decisions/standing.rs`, the precedent
  and attempts reviews, the questions report
- `src/decisions/attest.rs`, `src/decisions/fleet.rs`
- reader crate `session_questions.rs`, `session_questions/standing.rs`

### Phase 3: The program route

Add `--program` to `koto decisions answer` with its refusals, the holder
resolution, the marker and lock, the host note line, the write and the
ring; handle the three never-the-asker sites; refuse prompt and typed
answers to a need with options once a settlement counts; make the raiser's
settle take the `typed-question` marker, so the race between the route and
the settle is closed in this phase. Integration tests
for every PRD acceptance criterion on the route, including the race pairs
and the previous-release read.

Deliverables:
- `src/cli/decisions.rs`
- integration tests under `tests/`

### Phase 4: Settle by option and the cost cases

Accept `--option` on the raiser's settle, check the label, copy label and
meaning. Add the two timing cases and the 4 KiB check to
`tests/questions_cost.rs` for both the settle and the program route.

Deliverables:
- `src/cli/decisions.rs`
- `tests/questions_cost.rs`

### Phase 5: Docs and skills

Document the route in the CLI guide (`docs/guides/cli-usage.md`), with the two signals and the three
statements on what a program settlement shows and doesn't; update the
koto-user and koto-adhoc skills for the new flag, the settled-by values
and the agent refusal, and the koto-author skill where it describes
person answers; run their evals.

Deliverables:
- `docs/guides/cli-usage.md`
- `plugins/koto-skills/skills/koto-user/`, `koto-adhoc/`, `koto-author/`

## Security Considerations

**Input from the caller.** The route takes a handle, a label and a
program's name. The label must equal an offered option byte for byte, so
nothing new reaches storage through it. The name is stored and printed to
owners and agents, so the name check refuses control characters (C0 and
C1), bidirectional overrides and zero-width characters, and caps it at 128
bytes. koto never interprets the name, uses it as a path or looks anything
up by it.

**Trust boundary.** Any process running as the user who owns the store can
call the route, the same trust koto extends to every decision write. What
is new is that such a caller, outside an agent session, closes a need
waiting on a person with no harness evidence: that is the feature, and the
owner ruled for simplicity over strength. An agent that clears both
signal variables passes the check, and its settlement reads as the owner's
through a program. So does any agent whose environment lacks both signals
without hiding anything: one under a harness that doesn't set
`CLAUDE_CODE_SESSION_ID`, one in a sandbox, container or scrubbed shell
that strips it, or one with no anchor where koto-skills isn't installed.
The real boundary is "a caller that carries neither signal", and that is
the residual risk, which the owner's ruling accepts and the CLI guide
states in those terms. The refusal message not naming the variables is a
courtesy, not a control: its `field` says which signal tripped. A process with direct file
access could forge a host-note line or an entry, but it can already forge
an unsigned prompt answer and its note the same way, so the route opens no
new path.

**No stronger reading by accident.** A program-route entry always reports
settled-by `person-program` and reading `program`, never `verified` or
`remote`. `--program` conflicts with `--prompt` and `--typed`, and the
shared `--surface` flag doesn't accept `program`, so no call can write a
program answer that claims harness evidence. A name like "terminal" is
shown only as the program's name.

**What a program settlement unlocks.** A counted program answer is an
accepted settle basis, so a forged one also lets the raiser settle its
other `decision` needs with the same label. And once it counts, the
owner's own prompt or typed answer to that need is refused as closed, so a
wrong settlement isn't replaced: the owner corrects it by having a new
need raised. The name is self-asserted, so readers treat it as a label,
not as which program called; it may hold up to 128 bytes of ordinary text,
which an agent reading the run read sees as data in a JSON field.

**Other machines.** A machine sharing a cloud bucket could write a program
entry into a synced raiser, but another machine never counts it: counting
needs this host's own note line, and the note sits outside what sync
carries and is sealed to this host. A remote entry, forged or real, reads
only as an uncounted `person-program` entry and never closes a need here.

**Data exposure.** The record adds the program's name and empty observed
signal fields; no credential, token or environment value is stored, and a
refusal names the signal's kind, not its value. Under the cloud backend
the entry syncs like any decision. The name may reveal which tool the
owner uses, which is low sensitivity.

**Not applicable.** The design adds no dependency, downloads nothing and
runs no external code, and koto reads no file or variable of any calling
program.

## Consequences

### Positive

- A program acting for the owner closes a need with one call and no setup,
  and every read says plainly that the owner settled it through a program.
- The split between counting and reporting means no read can show a
  program answer as verified evidence, while every gate treats it as the
  owner's.
- Older koto reads the new entry and reports the need as open, so a mixed
  fleet errs toward waiting rather than toward a false settlement.
- Taking the typed-question marker on the raiser's settle, which it doesn't
  take today, also closes a race where two of the raiser's own settles
  could both land.

### Negative

- The rule that an `answered` answer never sits in the asker's session
  gets its first exception, and three sites
  that assumed it must change.
- A settlement counts only on the machine that recorded it. A raiser
  running on another machine sees the need open and can only be settled
  there by the owner's prompt or typed answer.
- An agent that clears both variables gets through and is recorded as the
  owner through a program.
- Prompt and typed answers to a need with options become refusable once a
  settlement counts, which changes the prompt route.
- Every site that gated on a prompt or hard-coded `verified` changes in
  one phase, a wide diff across the reads.

### Mitigations

- The three never-the-asker sites are named in the architecture and each
  gets a test.
- The reach limit is stated in the CLI guide; a later feature can add a signature with no change to the record.
- The CLI guide states what a program settlement does and doesn't prove,
  including that any caller without either signal passes.
  `KOTO_AGENT_ID` is the named first addition if clearing shows up.
- The prompt-route change applies only to needs with options, which typed
  needs introduces; plain questions keep today's rule.
- Phase 2 lands the counting and reporting split with no new write path,
  so the existing test suite checks the wide diff before the route exists.
