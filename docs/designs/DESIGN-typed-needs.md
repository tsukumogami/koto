---
schema: design/v1
status: Planned
problem: |
  koto's only record of what a session wants from a person is an `escalate`
  question whose options are packet labels with no meaning, and every open
  question counts toward the terminal tick's `open_question` hold, the owner
  gate and the per-run limit of twenty. The tree-scoped read (`decisions open
  --person --at`) returns items without a kind or options, and a session with
  no workflow has no read of what became of the questions it raised.
decision: |
  A need is an `escalate` question whose subject adds `need_kind` (ask,
  action, check, review) and `options` (label, meaning, description), raised
  with a `--need-file` and validated per kind; koto writes the packet from
  the need so the existing attested answer routes carry the meanings. An
  answer copies the chosen `option` and its `meaning`, and free text on a
  need with options is refused. The open-question hold and the owner gate
  count only asks, the limit of twenty counts every need, and the scoped read
  `decisions open --person --at` adds `need_kind`, `options`, `need`,
  `recipient` and a `limits` list, enforced at 2 and 5 seconds in release
  tests. A new run-scoped read, `koto decisions raised`, gives any session
  its needs back; no plain-text list ships. An ask, check or review to a
  person is refused unless it cites the raiser's own undecided attempt and
  carries context, problem, question and reasoned options, recommendation
  first.
rationale: |
  Riding on `escalate` keeps resolution, person answers and their
  signatures, pass-ups, wakes, cleanup holds and the tree walk unchanged, so
  the feature is fields and filters rather than a second path. Filtering at
  the hold and the gate instead of in the shared open test keeps the limit
  and cleanup counting every need. Copying the meaning from the need, bound
  by the existing digest, removes label matching without a new attestation
  domain, which leaves the next signature change to who-settled. The full
  scan stays because its sibling reads already meet the same bound at ten
  times the store; a measured baseline decides whether to bound it.
upstream: docs/prds/PRD-typed-needs.md
decision_provenance: inline-resolved
---

# DESIGN: Typed needs

## Status

Planned

## Context and Problem Statement

A question in koto is an `escalate` decision whose subject carries a typed
recipient (`session:`, `anchor:` or `person:`). The subject shape is fixed in
`src/decisions/body.rs` (`ESCALATE`: required `question`, `text`, `recipient`;
optional `packet`, `label`, `need`, `state`, `key`, `links_to`), and the shared
reader crate (`koto-session-reader/src/decisions/body.rs`) parses the same
shape for other tools. Nothing records a question as closed: `resolve()` in
`src/decisions/questions.rs` derives open, answered, settled or withdrawn on
every read from the addressee history and the closing entries.

The feature asks for four kinds of need a session can raise to a person: an
`ask` (an answer owed), an `action` (a step only the person can take), a
`check` (an assumption to confirm or correct) and a `review` (a result to look
at). Each need offers one to 64 options, and each option carries a meaning
from a closed set, `confirmed`, `declined`, `overturned` or `done`, limited
per kind: an ask admits confirmed, declined and overturned; an action admits
done and declined; a check admits confirmed and overturned; a review admits
confirmed, declined and overturned. The meaning is fixed when the need is
raised. A question raised as today, with no kind, reads as an `ask`, and a kind
is accepted only on a need addressed to a person.

Five parts of the existing code are in the way.

**Options have no meaning.** Options live today in packet content stored by
`decisions content` and referenced by the subject's `packet` hash; the parser
in `src/decisions/prompt.rs` reads each option's `label` and ignores the rest.
A person's answer through `--typed ... --option` or `--prompt` records the
picked label as the answer's `text` (`src/cli/decisions.rs`, around line
1905), and the signed attestation (`koto-answer-attestation-v2`) signs that
label and the packet's digest. A raiser learns the outcome only by comparing
that text to the labels it wrote.

**Every open question counts as one.** Three counts share the `is_open` test.
`raised_open` drives `tick_hold`, which keeps the raiser at its terminal tick
with retention reason `open_question`. `Combined::gate_json` in
`src/decisions/fleet.rs` fails the owner gate (`decisions open --person --at
--gate`) on any open item. `open_to_person`, called by `check_person_limit`,
refuses a raise or a pass-up to a person that would make the run's
twenty-first open item waiting on a person (`PERSON_LIMIT = 20`). The PRD
needs `action`, `check` and `review` to leave the first two unchanged and all
kinds to count toward the third.

**The tree-scoped read lacks the fields.** `fleet::open_fleet` builds a
`Combined` whose items (`item()` in `fleet.rs`) carry identity, question,
raiser, machine, age, `waiting_on`, a lifecycle `kind` (open, carried,
settled-on-intent), links and anomalies, but no need kind and no options. Its
output is `{v, items, unread}` and the feature must keep that shape, adding
fields only. Note the name clash: the item's existing `kind` field already
means the question's lifecycle state.

**A workflow-less raiser can't read its settlements.** `questions::report`
gives `koto next` a `questions` array of answered, uncited questions, but only
through `koto next`, which needs a workflow, and it reports only answers with
outcome `answered`, never a withdrawal. `decisions open --at` lists open
questions only. No read takes a session name and returns each question it
raised with its state and outcome.

**The read's cost scales with the store.** Under the local backend,
`open_fleet` reads every session in the store and builds an `Index` over all
of them before filtering by tree membership, as every sibling open read does.
`tests/questions_cost.rs` holds `decisions open --person` and `decisions open
--at` to 5 seconds on a 1,000-session store in release builds and doesn't time
the `--person --at` form at all. The PRD sets the bound for the scoped read at
2 seconds for a tree of 50 sessions holding 200 open needs in a store that
also holds a second tree of that size, on the 2-vCPU runner the release suites
use, plus the existing 5-second bound at 1,000 sessions.

The design also has to keep the format open for a later feature that records
who settled a need: a settlement written now must keep its decision format
version when that feature adds fields.

## Decision Drivers

- **Extend, don't replace.** The scoped read stays `decisions open --person
  --at` and its subtree walk; the PRD forbids a second tree-scoped command and
  any workspace-wide read behind it. Existing output fields don't change name
  or meaning.
- **Old records read the same.** A question with no kind reads as `ask`, and
  every field returned today is unchanged in `decisions open` (all three
  forms), `decisions show` and `koto next`. An older koto reading a typed need
  must not misread it as something else.
- **Meaning is fixed at raise time.** The settling entry copies the meaning
  from the need; nothing at settle time can choose or change it. A settlement
  with options is by option only; free text is refused.
- **Raising never stops.** A need records and returns; the raiser's next tick
  advances as it would have without it.
- **The counts diverge on purpose.** Non-question kinds leave the
  `open_question` hold and the owner gate as they were, and every kind counts
  toward the limit of twenty. The reads that compute each must say which test
  they apply.
- **Stated cost.** 2 seconds for the scoped read on the 100-session two-tree
  store, 5 seconds on 1,000 sessions, release build, 2-vCPU runner, and the
  cloud backend's existing 3, 10 and 20 second deadlines with cuts named in
  `unread`.
- **Shared reader.** Every new field is parsed in `koto-session-reader` so
  other tools read what koto reads.
- **Room for who-settled.** No signature or format version change that a
  later who-settled feature would have to undo.
- **Small surface.** The PRD rules out a plain-text list; new CLI surface is
  kept to what the requirements name.

## Considered Options

### Decision 1: Where a need's kind, options and meanings live

Resolved inline.

A raise today is `koto decisions record <session> --kind escalate --subject
field=value ...`, with string values only. Options live in packet content
stored by `koto decisions content`, referenced from the subject by hash, and
koto reads only their labels. The question is where the kind and the options
with their meanings go, and how a raise supplies a list of objects.

Key assumptions:

- Subject values are JSON values, so a list of option objects fits within the
  16 KiB body limit and the 64-entry list limit.
- Shape checks on the `escalate` subject run at write time; reads parse stored
  subjects field by field and tolerate fields they don't know. The
  implementation confirms this in both crates before anything else lands.

#### Chosen: inline `need_kind` and `options` subject fields, supplied by `--need-file`

The `escalate` subject gains two optional fields, `need_kind` and `options`.
`need_kind` is one of `ask`, `action`, `check`, `review`; `options` is a list
of `{label, meaning, description?}`. A raise supplies both through a new
argument, `--need-file <path|->`, holding `{"need_kind": ..., "options":
[...]}`; `--subject` keeps carrying the string fields. When a typed need is
raised, koto writes the packet content itself, `{question, options: [{label,
description?, meaning}]}`, and sets the subject's `packet` to its hash, so a
person's answer goes through the existing prompt and typed routes and the
attested content digest covers each option's meaning. A typed raise that also passes `--subject packet=...` is refused, so the
packet a person answers from is always the one koto built from the need, and
`--subject need_kind=...` or `--subject options=...` without `--need-file` is
refused with a pointer to it. The subject is the record every read already resolves,
so the fields reach `decisions open` in all three forms, `decisions show`,
history and `koto next` without a second lookup. The subject field is named
`need_kind` rather than `kind` because the fleet read's items already carry a
`kind` field meaning the question's lifecycle state (open, carried,
settled-on-intent), and the PRD forbids changing an existing field's meaning;
the PRD's "kind" is `need_kind` in every record and output.

#### Alternatives Considered

**Options only in packet content, kind in the subject.** Every read would have
to load the packet store to show options, and the cloud fleet read would need
another fetch per item. Rejected on cost and on the extra lookup.

**A new decision kind for needs.** Resolution, answers, pass-ups, wakes and
attestations all key on `escalate`. A new kind would need its own path through
every one of them. Rejected as a rebuild where the PRD asks for an extension.

**Reuse the `need` subject for the kind.** `need` already says what the raiser
lacks (`decision`, `credential`, `reserved-step`) and drives whether the
raiser may settle; the PRD keeps it beside the kind.

### Decision 2: How a settlement carries the option and its meaning

Resolved inline.

A person's answer through `--prompt` or `--typed ... --option` records the
picked label as the answer's `text` and signs it, with the packet's digest, in
a v2 attestation. The PRD needs the settlement to carry the label and the
meaning raised for it, refuse free text on a need with options, and leave the
format open for a later who-settled feature.

Key assumptions:

- The answer's subject shape accepts two more optional fields in both crates.
- When several answers target a need, the existing resolution picks the one in
  effect, and that one is the one every read reports.

#### Chosen: the answer subject gains `option` and `meaning`, copied from the need

`handle_answer` already resolves the question before it writes and already
checks `--option` against the packet's labels. For a need with `options`, it
looks the chosen label up in the need and writes `option` (the label) and
`meaning` (the need's meaning for that label) beside `text`, which stays equal
to the label so existing readers see what they see today. No flag sets
`meaning`. The attestation keeps domain v2 and signs the label and content
digest as now; the digest covers the meanings because koto wrote the packet
from the need (Decision 1), so a verified answer can't be relabelled to
another meaning. Readers report the meaning the need gives for the recorded
label; an answer whose stored `meaning` disagrees is reported with the need's
meaning and an entry in the item's existing `anomalies` list. On a need with
options, `--words`, `--words-file` and a session's `--text` answer exit 2 on
field `option`, and an answer to a need id that doesn't exist keeps its
existing `decision_not_found` refusal. A raiser's withdrawal keeps its route
and records no meaning. A later who-settled feature adds its fields beside
`option` and `meaning`; readers ignore answer fields they don't know.

#### Alternatives Considered

**Store nothing on the answer and derive the meaning at read time.** Correct,
but every reader, other tools included, would have to join the need. Storing
it makes the answer describe itself, and the need still wins on a mismatch.

**Sign the meaning in a new attestation domain.** Older koto verifies v2
only and fails closed, so every typed settlement would read unverified on an
older host, and the digest already binds the meaning. The next attestation
change belongs to who-settled.

**Map free text to a meaning.** There is no defensible mapping, and the PRD
refuses free text on a need with options.

### Decision 3: How the hold, the gate and the limit apply the kind

Resolved inline.

One test, `is_open`, feeds the terminal tick's `open_question` hold, the
owner gate and the limit of twenty. The PRD needs `action`, `check` and
`review` to leave the first two unchanged, every kind to count toward the
third, and the read to name any run past twenty without refusing.

Key assumptions:

- A run past twenty can only come from an older koto or a reopen; the write
  path keeps refusing the twenty-first.
- The index the fleet read builds under the local backend holds the whole
  store, so the run count it takes is the write path's count. Under the
  cloud backend it counts what the read could reach, and a cut part is named
  in `unread`.

#### Chosen: filter at the two consumers, and add a `limits` list

A helper in the reader crate, `counts_as_question(body)`, is true for an
`escalate` with no `need_kind` or with `need_kind: ask`. `raised_open` (and so
`tick_hold`) filters bodies through it. `Combined::gate_json` works on the
read's JSON items, not bodies, so it filters on each item's `need_kind`
field, which carries the same answer: only `ask` items enter its open and
closed split, so a settled-on-intent action leaves `closed` as an open one
leaves `open`. The verdict adds an `other_needs` list naming each open item of
another kind (identity and `need_kind`); it never changes `pass`, and it keeps
a passing gate from reading as "nothing waits on the person". The other kinds
still list in the read's `items` but never fail the gate or hold the terminal
tick. A stored need whose `need_kind` is unknown, or that carries a kind on a
non-person recipient (a record no current koto writes), reads as `ask` with an
entry in `anomalies`, so a bad record fails closed into the counts. `is_open` keeps meaning "open", so cleanup holds (`holds_of`),
`decisions open --at` and the fleet read still see every need, and a pending
action keeps its raiser from being pruned, so its settlement can be read back.
`open_to_person`, behind `check_person_limit`, already counts every open
question to a person in the run, so it counts every kind with no change; its
refusal message says "open needs" instead of "open questions". For every run with at least one item in the read, the fleet read
takes the same count the write path takes, `open_to_person` over the index it
already built (every open need of the run waiting on any person, whether or
not this read lists it), and adds a top-level `limits` list with one entry,
`{session, open, limit: 20}`, for each run whose count passes twenty, naming
the run's newest session. The list is
empty otherwise. The rule the read states is the existing one: it lists
everything and refuses nothing; the limit binds raises and pass-ups only.

#### Alternatives Considered

**Make non-question kinds fail `is_question`.** They would drop out of the
read, the answer routes, wakes and cleanup holds. Rejected.

**Filter inside `is_open`.** That would also change the limit count and the
cleanup holds, which the PRD keeps.

**A per-item `past_limit` flag.** It repeats one fact on every item of a run
and gives no count; one entry per run states the limit once.

### Decision 4: How the scoped read is extended and held to its budget

Resolved inline.

`fleet::item()` builds each item of `decisions open --person --at`. Under the
local backend the read scans the whole store, as its sibling reads do. The
PRD sets 2 seconds for a 50-session, 200-need tree in a 100-session store,
three runs in a row on the 2-vCPU release runner, and 5 seconds at 1,000
sessions.

Key assumptions:

- No measurement was run while designing. The sibling reads already meet
  5 seconds at 1,000 sessions with 200 questions and the same scan shape, and
  the acceptance store is a tenth of that size.
- The `release-suites` job runs on the 2-vCPU runner the PRD names.

#### Chosen: add fields to the items, keep the scan, and enforce the budget in release tests

Each fleet item adds `need_kind` and `options` (each option's label, meaning
and any description) and, matching what the `--at` form already shows, `need`
and `recipient`. The `--person` and `--at` forms add `need_kind` and `options`
to their elements the same way, so all three forms agree. The top level adds
`limits` (Decision 3). The read keeps its full scan. Before the read changes, the
implementation measures a baseline release-build time on the acceptance
store; if it passes half the budget, the local scan is bounded to tree
members and the holders of records aimed at them (the shape `Index::bounded`
already has) as part of the read's changes. The enforced tests land after
the read's fields. A new release-suite test, `tests/needs_cost.rs`, builds
the two trees through the binary and times three consecutive runs against
2 seconds; `tests/questions_cost.rs` adds the `--person --at` form against its
5-second bound at 1,000 sessions. Debug builds check counts only, as those
tests already do.

#### Alternatives Considered

**Bound the local scan now.** Answers live in the answering sessions' areas,
so a bounded scan changes how the read finds its inputs. That is a rebuild of
the read for a budget the existing scan very likely meets, and it stays
available if the measurement says otherwise.

**Report the time in a soft benchmark only.** The PRD asks for an enforced
bound.

### Decision 5: The read a session with no workflow uses

Resolved inline.

`questions::report` walks a session's run (the session and the sessions it
continues through `--continues ... --supersede`), resolves each question the
run raised and backs `koto next`'s `questions` array, but it reports only
answered, uncited questions and runs only inside `koto next`. The PRD needs a
read taking one session name that lists open and closed needs with their
state, option, meaning and settled time, and that isn't a second tree-scoped
read.

Key assumptions:

- The read uses the local store only, as `report` does; a settlement given on
  another machine shows after sync, as it does for `koto next`.
- An anchor can be named, since anchors raise questions too.

#### Chosen: `koto decisions raised <session> --format v1`

A new read beside `decisions open` reuses `report`'s run walk and `resolve`,
with no citation filter and every state. Its output is `{v, session, needs:
[...]}`, each element carrying `identity`, `session`, `id`, `question` and
`need_kind`, and a `state` taken from the closing entry `resolve()` puts in
effect: `open` when none; `settled` for an `answered` entry (a person's or
an addressee session's) or the raiser's own `settled` close; `withdrawn` for
the raiser's `withdrawn`. A closed need adds `closed_at`, the time of that
entry. An answer that chose an option adds `option` and `meaning`, with the
answer's `decider` and the `reading` `koto next` already gives (verified on
this host, or the remote reading), so a raiser can tell a verified person's
settlement from one this host can't verify. A raiser's own `settled` close
and a withdrawal carry no option or meaning. A session that
raised nothing gets an empty `needs` and exit 0. Because the walk includes
predecessors, the successor of a superseded session lists both sessions'
needs. `koto next` keeps its `questions` report and citation rule and adds
`need_kind`, `option` and `meaning` to each element.

#### Alternatives Considered

**`decisions open --at <session> --closed`.** `--at` is tree-scoped (raised
at, addressed to, or below the position); adding closed items there widens a
tree read, which the PRD forbids, and mixes questions addressed to the
session with its own needs.

**`decisions list <session>`.** It lists the session's own decisions; answers
live in the answering session's area, so it can't show a settlement without
the join this read adds.

### Decision 6: What an ask must carry before it reaches a person

Resolved inline. It follows the owner's ruling of 2026-12-17: a person must never
be the one who sends back an ask that skipped the decision or arrived
half-formed.

Today koto ties an attempt to a question only through `basis`, and nothing
at the raise reads it. The rule that a session tries to decide before it
asks lives in shirabe's question procedure and in its pass-up, so
`koto decisions record --kind escalate --subject recipient=person:owner`
with no attempt and a bare question reaches the owner. The question is where
koto refuses such an ask, and what counts as a well-formed one.

Key assumptions:

- An attempt (a `judgment` with a `result`) recorded in the raiser's own run
  can be resolved from the local store at write time, as the `questions`
  report on `koto next` already resolves a citation.
- shirabe's `question raise` already cites its attempt in the `escalate`'s
  `basis` and writes `context`, `problem`, `question` and `options` with a
  `reason` each, recommendation first, so the rule refuses nothing it sends.

#### Chosen: refuse at the person boundary, on both raise and readdress

The rule applies to every write that addresses an ask to a `person:*`
recipient: `decisions record --kind escalate` and `decisions readdress --to
person:*`. An `escalate` with no `need_kind` counts as an ask, as it does
everywhere else in this design. It has two parts, and a raise must meet both.

- **A tied attempt.** The `escalate`'s `basis` names an attempt with result
  `undecided`, recorded in the raiser's own run (the raiser, the sessions it
  continues and those that continue it) no later than the raise and not
  reversed. On a readdress to a person, the readdressing session cites its
  own attempt tied to the question, as shirabe's pass-up already requires,
  so a pass-up can't carry a bare ask to a person. A raise without one exits
  2 on field `basis` with code `attempt_required`, and writes nothing.
- **A shaped ask.** The content the person answers from carries `context`,
  `problem` and `question`, each a non-empty single paragraph (no blank
  line), and at least two options, each with a non-empty `reason` that
  justifies it. The first option is the recommendation, and the rest are
  its alternatives. For a typed need these parts live in the need file
  (`context`, `problem`, and `reason` on each option, beside `label` and
  `meaning`), and koto writes them into the packet it builds. An untyped
  ask must reference a packet through its `packet` subject, and its parts
  are read from that packet. shirabe records the `escalate` first and
  writes the packet with `decisions content write` right after, so the
  check runs where the content arrives: at the raise when the packet is
  already stored, and otherwise at the `content write` that stores it,
  which refuses content missing a part for an ask addressed to a person. A
  missing or empty part exits 2 with code `ask_incomplete`, naming the part
  (for example `options[1].reason`, or `subject.packet` for an untyped ask
  with no packet), and writes nothing.

Two exemptions, each for a stated reason:

- **Session-to-session asks.** These are exempt. The friction the owner
  named lands where a person reads, and an ask between sessions reaches a
  person only through a readdress or a fresh raise to a `person:*`
  recipient, each of which this rule checks. A coordinator answering a
  worker is itself running the decision procedure, and forcing a shaped
  packet on every hop would only tax agents with no gain for the person.
- **Non-choices.** An `action` need, and an untyped `escalate` whose
  shirabe `need` subject field names something other than `decision` (a
  credential, or a step only the owner can take; shirabe sets `decision`
  on every question it raises), are exempt from the tied attempt, because there is nothing to
  decide. shirabe's procedure already raises these with no attempt. They
  still need the shaped parts, since the person still picks how it goes.
  `check` and `review` needs ask the person to confirm a judgment the
  session made, so they need both parts, like an ask.

#### Alternatives Considered

**Enforce only in shirabe.** It is already there, and it is what failed: any
caller of koto, and any skill that skips the procedure, reaches the owner.
Rejected because the owner's rule is about what reaches the person, and koto
is the one path every caller shares.

**Check the shape only, not the attempt.** It is cheaper and refuses the
half-formed ask, but it still lets a session hand the owner a decision it
never tried to make. Rejected on the ruling's first half.

**Refuse every untyped escalate to a person.** This would force every caller
onto `--need-file`, but it breaks shirabe's raise path, which writes a
well-formed packet and an attempt today. Rejected: the rule checks what the
person receives, not which flag carried it.

## Decision Outcome

The first five choices make one change to one record. A need is an `escalate`
question whose subject carries `need_kind` and `options`, so everything koto
already does with a question (resolution, person answers and their
attestation, pass-ups, wakes, cleanup holds, the tree-scoped walk) works on
it unchanged. koto writes the packet from the need, so the existing answer
routes offer the right labels and the existing signature binds the meanings.
An answer copies the chosen option and its meaning into its own subject, and
every read reports the meaning the need gives for that option, so nobody
matches label text.

The counts split at their consumers rather than in the shared open test:
the terminal tick's hold and the owner gate count only asks, the limit of
twenty counts every need, and cleanup keeps holding a raiser while any of its
needs is open. The scoped read gains `need_kind`, `options`, `need`,
`recipient` and a top-level `limits` list and keeps `{v, items, unread}`; its
cost is enforced by release-build tests at 2 and 5 seconds. A session with or
without a workflow reads its needs back: `koto next` through its existing
report, and any session through `koto decisions raised`.

The sixth choice guards the person's end of that record. koto refuses an
ask, check or review addressed to a person unless its basis cites the
raiser's own undecided attempt and its content carries context, problem and
question paragraphs and two or more reasoned options, the recommendation
first. A readdress to a person needs the readdressing session's own
attempt. Session-to-session raises are exempt, and so are action needs and
shirabe's credential needs, from the attempt only.

The PRD's question on a plain terminal list is answered as it decided: none
ships, and `--format v1` stays the only format of `decisions open`.

## Solution Architecture

### Overview

The feature widens the `escalate` subject, teaches the answer path to copy a
meaning, filters two consumers of the open test, adds fields to three
existing read outputs and adds one run-scoped read. No new decision kind, no
new tree walk and no format version change.

### Components

- **Subject shape** (`src/decisions/body.rs`, `koto-session-reader/src/decisions/body.rs`):
  `ESCALATE.optional` gains `need_kind` and `options`. Validation, beside the
  existing `need` and `label` checks, enforces the PRD's refusals: unknown
  kind; a kind with a non-`person:` recipient; a kind with no options; an
  option without `label` or `meaning`; a meaning outside `confirmed`,
  `declined`, `overturned`, `done`; a meaning outside the kind's row (ask:
  confirmed, declined, overturned; action: done, declined; check: confirmed,
  overturned; review: confirmed, declined, overturned); duplicate labels
  (byte comparison); more than 64 options; a label over 128 bytes; a body over
  16 KiB; a label or description holding a control character (C0 or
C1), a bidirectional override or a zero-width character. The need file is
read with a hard cap of 16 KiB plus one byte, only from `-` or a regular
file, and a JSON object with a duplicate key is refused, so koto and the
reader crate can't parse one need two ways. Each refusal exits 2 with `invalid_decision`, the offending `field`
  (for example `subject.options[1].meaning`) and a reason, and writes nothing.
  The answer subject gains optional `option` and `meaning`.
- **Reader helpers** (`koto-session-reader/src/decisions/questions.rs`):
  `need_kind_of(body)` returns the kind, `ask` when absent; `options_of(body)`
  returns the parsed options; `counts_as_question(body)`; and
  `meaning_of(need, label)`. These are the shared parse other tools use.
- **Raise path** (`src/cli/decisions.rs`, `decisions record`): a new
  `--need-file <path|->` argument, accepted only with `--kind escalate`, merges
  `need_kind` and `options` into the subject. For a typed need koto stores the
  packet content from the question and options and sets `packet`; a supplied
  packet whose labels differ is refused on field `subject.packet`.
  Under the cloud backend that packet syncs as content written by `decisions
content` does today. `check_person_limit` is unchanged apart from its
message. A pass-up (`decisions readdress`) keeps the need's kind and options;
moving a typed need to a session or anchor is refused on field `to`, since
needs are person-only.
- **Answer path** (`handle_answer` in `src/cli/decisions.rs`): for a need with
  options, `--prompt` and `--typed --option` resolve the label against the
  need and write `option` and `meaning`; `--words`, `--words-file` and
  `--text` exit 2 on field `option`. Attestation unchanged.
- **Counts** (`src/decisions/questions.rs`, `src/decisions/fleet.rs`):
  `raised_open` filters bodies by `counts_as_question`; `gate_json` keeps
  only items whose `need_kind` is `ask` for its open and closed split and
  lists the rest in `other_needs`; `open_to_person` unchanged; `limits` is
  computed with `open_to_person` per run.
- **Read outputs**: `element()` (the `--person` and `--at` forms) and
  `fleet::item()` add `need_kind` and `options`; `item()` also adds `need` and
  `recipient`; `Combined::to_json` adds `limits`; `report()` adds
  `need_kind`, `option` and `meaning` to each `questions` element; `decisions
  show` (`src/decisions/standing.rs`) and history
  (`src/decisions/history.rs`) print `need_kind`, `options`, `option` and
  `meaning` when present. The packet content carries each option's meaning
  beside its label, so `decisions show` and any tool that renders the packet
  for a person shows what each choice means.
- **Run read** (`src/decisions/questions.rs`, new `raised()`; CLI `decisions
  raised`): the run walk from `report()` and `resolve()` for every question
  the run raised, in every state.

### Key Interfaces

Raise:

```
koto decisions record <session> --kind escalate \
  --subject question="Ship the default?" --subject text="..." \
  --subject recipient=person:owner --need-file need.json
```

with `need.json`:

```json
{"need_kind": "ask",
 "options": [{"label": "yes", "meaning": "confirmed"},
             {"label": "no", "meaning": "declined", "description": "keep the old default"}]}
```

Scoped read item (fields added to today's):

```json
{"identity": "...", "kind": "open", "need": "decision", "need_kind": "ask",
 "recipient": "person:owner",
 "options": [{"label": "yes", "meaning": "confirmed"}, {"label": "no", "meaning": "declined"}]}
```

and at the top level `"limits": [{"session": "worker-7", "open": 23, "limit": 20}]`.

Run read:

```json
{"v": 1, "session": "worker-7",
 "needs": [{"identity": "...", "session": "worker-7", "id": "...",
            "question": "Ship the default?", "need_kind": "ask",
            "state": "settled", "option": "no", "meaning": "declined",
            "settled_at": "2026-12-16T10:00:00Z"}]}
```

`koto next` `questions` element: today's fields plus `need_kind`, `option`
and `meaning`.

### Data Flow

A session raises a need: koto validates the body, checks the run's limit,
writes the packet and the `escalate` entry, rings nobody (a person recipient
is never rung) and returns; the session's next tick advances, and its
terminal tick isn't held by a non-ask need. The owner reads `decisions open
--person owner --at <top>`: the walk finds the tree's members, candidates are
filtered to members and to the person, each item carries its need kind and
options, and `limits` names any run past twenty. The owner answers by option;
koto checks the label against the need, writes `option` and `meaning` on the
answer, signs it as today and rings the raiser. The raiser reads the meaning
in its next `koto next` `questions` element, or with `koto decisions raised`
when it runs no workflow.

## Implementation Approach

### Phase 0: Baseline

Time the current `decisions open --person --at` on the acceptance store
(two 50-session trees, 200 questions each) in a release build, three runs.
If it passes 1 second, the bounded scan joins Phase 4.

Deliverables:
- a recorded baseline in the first pull request's description

### Phase 1: Shared parse and subject shape

Add `need_kind` and `options` to the escalate shape and `option` and
`meaning` to the answer shape in both crates, the validation and refusals,
and the reader helpers. Confirm first that an older reader tolerates the new
fields on stored bodies.

Deliverables:
- `src/decisions/body.rs`, `koto-session-reader/src/decisions/body.rs`,
  `koto-session-reader/src/decisions/questions.rs`
- unit tests for each refusal and each kind's meaning row; a reader-crate test
  reading kind, options and meanings, and an answer's option and meaning, from
  a stored fixture, including one with an unknown extra answer field

### Phase 2: Raise and answer

`--need-file` on `decisions record`, the packet koto writes, settle-by-option
enforcement and the copied meaning on answers.

Deliverables:
- `src/cli/decisions.rs` (record and answer paths), `src/decisions/prompt.rs`
  if the packet parser needs the meaning
- integration tests: raise from an empty store and tick on; each malformed
  body; settle by `--prompt` and by `--typed --option`; unoffered label,
  `--words` and a missing id refused; a `credential` need with a kind keeps
  its settle refusal

### Phase 3: Counts

Add `need_kind` to the items of all three read forms (the gate filters on
it), filter `raised_open` and `gate_json`, add `other_needs` to the gate
verdict, and update the limit's message.

Deliverables:
- `src/decisions/questions.rs`, `src/decisions/fleet.rs`
- tests: terminal tick and owner gate identical with and without action,
  check and review needs, changed by an ask; twenty-first raise and pass-up
  refused across kinds, freed by a settle

### Phase 4: Read outputs

Add the remaining fields (`options`, and `need` and `recipient` on fleet
items) to `element()`, `item()`, `report()`, `decisions show` and history;
add `limits`; bound the local scan if Phase 0 called for it; update `docs/guides/cli-usage.md`.

Deliverables:
- `src/decisions/questions.rs`, `src/decisions/fleet.rs`,
  `src/decisions/standing.rs`, `src/decisions/history.rs`, docs
- tests: two unrelated trees scoped correctly; need kinds and options listed;
  another person's need excluded; `limits` for a reopened run past twenty and
  empty otherwise; old questions read `ask` with every earlier field unchanged
  against recorded output; `--format text` still exits 2

### Phase 5: The run read

`koto decisions raised`.

Deliverables:
- `src/decisions/questions.rs`, `src/cli/decisions.rs`, `src/cli/mod.rs`, docs
- tests: a workflow-less session with one settled and one open need, a
  superseded successor, a withdrawn need, an empty session

### Phase 6: Cost

Add the enforced tests against the read as Phase 4 left it.

Deliverables:
- `tests/needs_cost.rs`, `scripts/ci/release-suites.list`,
  `tests/questions_cost.rs`
- a cloud-backend test (fake bucket) where a stalled child shows in `unread`
  while reachable needs still list

## Security Considerations

**Input from the raiser.** A raise now reads a JSON need file written by the
raising session. It is read only from stdin or a regular file, with a hard
cap of 16 KiB plus one byte, so a device or a FIFO can't stall or exhaust the
raise. A duplicate JSON key is refused, so koto and the reader crate can't
resolve one need two ways. The 64-entry list limit applies, labels are capped
at 128 bytes and checked for duplicates byte for byte, and kinds and meanings
are closed sets checked per kind. Labels and descriptions holding a control
character, a bidirectional override or a zero-width character are refused,
because the packet built from them is what an agent shows a person in a
prompt; that also keeps two look-alike labels from differing only by an
invisible character. Every refusal writes nothing. The read's JSON output
escapes what remains. Under the cloud backend, records read
from the bucket go through the same parse, and a body this koto can't parse
is named in `unread`, as today.

**Binding the meaning.** A settlement's meaning can't be chosen by whoever
records it. koto copies it from the need, readers report the meaning the need
gives for the recorded label, and a stored meaning that disagrees is flagged
in `anomalies`. koto writes the packet from the need's options, meanings
included, and refuses any packet a typed raise supplies, so the content digest
the existing attestation signs covers each option's meaning: a verified
person's answer can't be relabelled to another meaning, and a person can't be
shown one set of options while another is recorded.

**Who may settle.** Unchanged. A person's answer still needs a verified
prompt or typed record. A session's `--text` answer is refused on a need with
options, so an addressee session can't settle a person's need by free text.
The settle route for a program acting for the owner, and proof of who
settled, are a later feature; nothing here signs or trusts a new party.

**Fail-closed reads.** Validation runs at write time, so a read can meet a
record written another way. A stored need with an unknown kind, or with a
kind on a non-person recipient, reads as `ask` with an anomaly: it counts
toward the open-question hold and the owner gate rather than slipping out of
them.

**Trusting a settlement.** `decisions raised` and the `koto next` report
carry each answer's `decider` and `reading` (verified on this host or not),
so a raiser can tell a verified person's choice from an answer this host
can't verify before acting on a meaning such as `done`. A free-text answer an
older koto accepted reads as `settled` with no meaning, never as a meaning.

**Scope of the read.** Tree scoping is unchanged: candidates must belong to
walked members and match their session ids, so a need from another tree
doesn't reach the owner's read. The limit of twenty still counts every kind,
so typed needs can't be used to flood a person past it.

`decisions raised` reads the run of the session it names, which the caller
could already read in full from the same local store (`decisions list`); it
grants no access the store's file permissions don't.

**Residual risk.** A passing owner gate now means no ask is open, not that
nothing waits on the person: actions, checks and reviews can still be open.
The gate's `other_needs` list names them so a caller sees the difference. The
raiser picks the kind unchecked, so a session could mark an ask as an
`action` to keep the gate passing and its own terminal tick unheld. The gate
is a check over what sessions record, not a control against a session that
misreports, and such a session could already decline to raise at all; the
need still lists in the owner's read with its kind and options. This is the
trade the PRD makes in asking that non-question needs leave the gate where it
was, and the coordinator or owner reading the gate should know it.
Option descriptions are free text stored, and under the cloud backend
synced, like question text today; the CLI guide tells raisers not to put
secrets in them.

No new dependency, permission, download or executed artifact is involved.

## Consequences

### Positive

- Every existing question path works on needs unchanged, so the feature is
  mostly fields and filters rather than new machinery.
- Meanings are bound by the existing signature through the packet digest, so
  a verified settlement can't be relabelled.
- The counts are explicit: one helper says what counts as a question, and the
  limit keeps protecting the person's attention for every kind.
- A session with no workflow gets a read of its needs for the first time.

### Negative

- The PRD's "kind" is `need_kind` in every output, a name a reader of the PRD
  has to map.
- The scoped read's cost still grows with the whole local store, not the
  tree.
- A passing owner gate no longer means nothing waits on the person; it means
  no ask does.
- An older koto reading a typed need sees a plain question: it shows no kind
  or options, counts an action toward its open-question hold and gate, and
  accepts a free-text answer to it.
- `decisions raised` reads only the local store.

### Mitigations

- The design and the CLI guide say once that `need_kind` is the PRD's kind
  and why `kind` was taken.
- Release-build tests enforce the 2 and 5 second bounds, and the bounded scan
  is the named fallback if the measurement fails.
- Mixed-version hosts are a transition state: the attested digest still binds
  a person's chosen label, and a free-text answer written by an older koto
  reads as a settlement with no meaning, which `decisions raised` shows as
  such.
- The gate verdict's `other_needs` list names the open needs of other kinds.
- The local-only limit is the same as `koto next`'s report and is documented.
