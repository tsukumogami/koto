---
schema: plan/v2
status: Active
execution_mode: single-pr
split_mode_source: none
tracking_level: none
upstream: docs/designs/DESIGN-typed-needs.md
milestone: "Typed needs"
step_count: 6
---

# PLAN: Typed needs

## Status

Active

## Scope Summary

Typed needs ride on escalate questions: a session raises an ask, action, check
or review need with options and their meanings, settles by option with the
meaning copied onto the answer, and keeps working. Only asks hold the
open-question hold and the owner gate, the scoped read
`koto decisions open --person owner --at <session>` carries the need fields and
a `limits` list under a time bound the release suite enforces, and a new
`koto decisions raised` lets any session read its own run's needs.

## Decomposition Strategy

Walking skeleton. Step 1 takes one ask need with `yes`/`no` options from the
raise through `--need-file`, through the packet koto writes and the owner's
scoped read, to an answer by option and the raiser's next `koto next`, where
the copied meaning shows. Step 2 adds the counting rules that let non-ask needs
leave the tick and the gate alone. The outlines then widen the scoped read and
add `limits`, add the run read, and put the time bounds into the release
suites.

## Steps

### Step 1: an owner sees a typed ask with its options and settles it by option, and the raiser reads the meaning

**Goal**: Open the whole path one typed need travels, end to end, on a single input: one `ask` need addressed to `person:owner` whose options are `yes` (meaning `confirmed`) and `no` (meaning `declined`). The path runs from the raise (`koto decisions record <raiser> --kind escalate --subject question=... --subject text=... --subject recipient=person:owner --need-file need.json`) to the packet koto writes from the need, then to the owner's scoped read (`koto decisions open --person owner --at <session>`), then to the owner's answer by option (`koto decisions answer <raiser> <id> --in <answerer> --by person:owner` with `--typed ... --digest ... --option no` or `--prompt ...`), and ends at the raiser's next `koto next` `questions` element. Each link is only as wide as this one need requires. The refusals that guard this path ship with it, and a question stored before this change still reads as it did.

**Acceptance Criteria**:

- [ ] Starting from an empty store, `koto decisions record <raiser> --kind escalate --subject question="Ship the default?" --subject text="..." --subject recipient=person:owner --need-file need.json`, where `need.json` is `{"need_kind": "ask", "options": [{"label": "yes", "meaning": "confirmed"}, {"label": "no", "meaning": "declined"}]}`, exits 0 and returns the new decision's id. The raiser's next `koto next` advances exactly as it would have without the raise.
- [ ] `--need-file -` reads the same need from standard input and records the same need as the file form.
- [ ] After the raise, `koto decisions show` on the need prints `need_kind: ask` and both options with their meanings. The packet the subject points at holds the question and each option's label and meaning, so koto built the packet without the raiser calling `koto decisions content`.
- [ ] `koto decisions open --person owner --at <session>` lists the need as one item with `need_kind: "ask"` and `options` equal to `[{"label": "yes", "meaning": "confirmed"}, {"label": "no", "meaning": "declined"}]`. Every field the item carried before this change keeps its name and value, the item's existing `kind` field still reads `open`, and the output keeps its top-level `{v, items, unread}` shape.
- [ ] The owner answers through `--typed <harness>/<turn> --digest sha256:<hex> --option no` and the command exits 0. In a separate run, answering through `--prompt <harness>/<call>/<position>` with the prompt's choice `no` gives the same result. Either way, `koto decisions show` on the answer prints `option: no`, `meaning: declined`, and `text` equal to `no`.
- [ ] After the answer, the raiser's next `koto next` returns a `questions` element for the need carrying its existing fields plus `need_kind: "ask"`, `option: "no"` and `meaning: "declined"`.
- [ ] Answering with `--option maybe`, a label the need doesn't offer, exits 2. The message names the offered labels, and `koto decisions open --person owner --at <session>` still lists the need as open.
- [ ] On the need with options, answers through `--typed ... --words "<text>"`, `--typed ... --words-file <path>` and `--by session --text "no"` each exit 2 with `invalid_decision` on field `option`, and none of them records an answer: the need stays open in the scoped read.
- [ ] Answering a need id that doesn't exist still exits with the existing `decision_not_found` refusal.
- [ ] `koto decisions record ... --kind escalate --subject need_kind=ask` and `... --subject options=...` without `--need-file` each exit 2 with a message pointing at `--need-file`. Neither writes anything; the store stays empty.
- [ ] A typed raise that also passes `--subject packet=sha256:<hex>` exits 2 on field `subject.packet` and writes nothing.
- [ ] A need file whose second option carries a meaning outside the kind's allowed set, for example `"meaning": "done"` on an `ask`, exits 2 with `invalid_decision` on field `subject.options[1].meaning` and writes nothing. A meaning outside `confirmed`, `declined`, `overturned` and `done` is refused the same way.
- [ ] A question raised and stored the old way, with no `need_kind` and no `--need-file`, appears in `koto decisions open --person owner --at <session>` and in `koto decisions show` with every field it carried before unchanged, and reads as `need_kind: "ask"`. A plain-text answer to it (`--typed ... --words`, or `--text` from a session) still records and still reaches the raiser's `koto next` `questions` element as before, with no `option` or `meaning`.

**Check**: Run `cargo test --test decisions_typed_need_test`. It must pass, and its walkthrough test must start from an empty store and raise the `yes`/`no` ask with `--need-file`. The test then reads `koto decisions open --person owner --at <session>` and sees `need_kind: "ask"` with the two options and their meanings, answers with `--typed ... --option no`, ticks the raiser with `koto next`, and asserts that the `questions` element carries `need_kind: "ask"`, `option: "no"` and `meaning: "declined"`. The same file's refusal tests must pass, each asserting its exit code, error field and an unchanged store. To check by hand, run the same command sequence against a fresh `KOTO_HOME` with the `need.json` above and look for the same fields in each command's output.

**Dependencies**: None

**Files**: `src/decisions/body.rs`, `koto-session-reader/src/decisions/body.rs`, `koto-session-reader/src/decisions/questions.rs`, `src/cli/decisions.rs`, `src/decisions/prompt.rs`, `src/decisions/fleet.rs`, `src/decisions/questions.rs`, `src/decisions/standing.rs`, `tests/decisions_typed_need_test.rs`

### Step 2: action, check and review needs leave the terminal tick and owner gate alone and show in other_needs

**Goal**: Only `ask` needs hold a raiser at its terminal tick and fail the owner gate. Open `action`, `check` and `review` needs still list in the reads and still keep their raiser from being cleaned up, and the gate verdict names them in a new `other_needs` list so a passing gate doesn't read as "nothing waits on the person". The limit of twenty open needs waiting on a person keeps counting every kind, and its refusal says "open needs". A stored need whose `need_kind` isn't one of the four (or that carries a kind on a non-person recipient) is treated as `ask` and flagged in `anomalies`, so a bad record fails closed into the hold and the gate.

**Acceptance Criteria**:

- [ ] A session whose only open needs are an `action`, a `check` and a `review` to the owner reaches its terminal tick with the same `retention` output as a session with no open needs (`{"retained": false}`), with no `open_question` reason and no `open_questions` list.
- [ ] Adding one open `ask` to that session makes its terminal tick report `retention.reason: "open_question"` with `open_questions` listing exactly that ask's identity, and none of the action, check or review identities.
- [ ] A session with an older untyped question (no `need_kind`) still gets `retention.reason: "open_question"` at its terminal tick, as it does today.
- [ ] `koto decisions open --person owner --at <session> --gate` over a tree whose only open needs are action, check and review needs prints `pass: true` with an empty `open` list, and its `pass`, `open`, `closed` and `unknown` fields equal those of the same tree with no needs at all.
- [ ] The same gate verdict carries an `other_needs` list with one entry per open action, check or review need, each giving the item's `identity` and `need_kind`; with no such needs, `other_needs` is an empty list.
- [ ] Adding one open `ask` to that tree turns the gate verdict to `pass: false` with exactly that ask in `open`, while `other_needs` still names the three other needs unchanged.
- [ ] An `action` need settled on the owner's intent does not appear in the gate's `closed` list, and an open one does not appear in `open`; only ask items enter either list.
- [ ] Open action, check and review needs still appear in the `items` of `koto decisions open --person owner --at <session>` and `koto decisions open --at <session>`, and a session holding only an open action need is not pruned by cleanup while that need is open.
- [ ] With twenty open needs to a person spread across all four kinds in one run, a twenty-first `koto decisions record --kind escalate` to a person exits 2 with `field` naming the recipient flag, writes nothing, and its `error` message says "open needs" rather than "open questions" and names the limit of twenty.
- [ ] In the same full run, `koto decisions readdress <session> <id> --to <person>` that would make a twenty-first need waiting on a person exits 2 with the same "open needs" message and leaves the need addressed as before.
- [ ] Settling any one of the twenty (an action by option, or an ask) lets the next raise and the next pass-up to a person succeed with exit 0.
- [ ] A stored need whose `need_kind` is an unknown value reads with `need_kind: "ask"` and an entry in the item's `anomalies`, holds its raiser at the terminal tick with `open_question`, and fails the owner gate (it appears in `open`, not in `other_needs`); the same holds for a stored need carrying a `need_kind` on a non-person recipient.

**Check**: Run `cargo test --test decisions_retention_test --test decisions_gate_pass_test --test decisions_question_test` and see new tests pass that (a) compare a raiser's terminal-tick `retention` JSON and the owner gate verdict's `pass`/`open`/`closed`/`unknown` with and without open action, check and review needs and find them identical, then add one ask and see `retention.reason: "open_question"` with only that ask in `open_questions` and the gate flip to `pass: false` with only that ask in `open` and the three others in `other_needs`; (b) fill a run with twenty open needs mixing all four kinds, see a twenty-first `decisions record --kind escalate` and a `decisions readdress --to <person>` each exit 2 with an "open needs" message and nothing written, then settle one and see both succeed; (c) hand-write a need with `need_kind: "bogus"` into the store and see it read as `ask` with an anomaly, hold the tick and fail the gate. Then run `cargo test` and see the existing retention, gate and limit tests still pass apart from the updated limit message wording.

**Dependencies**: Step 1

**Files**: `src/decisions/questions.rs`, `src/decisions/fleet.rs`, `src/cli/decisions.rs`, `tests/decisions_retention_test.rs`, `tests/decisions_gate_pass_test.rs`, `tests/decisions_question_test.rs`

### Step 3: the scoped read lists need, recipient and options on every form and names runs past the limit

**Goal**: Every read form tells a person what each open need asks of them without a second lookup. Steps 1 and 2 already put `need_kind`, `options` and any `anomalies` on the `--person` and `--at` elements, on each `decisions open --person --at` (fleet) item and on `decisions show`, through the shared `add_need_fields` helper. This step adds what is still missing: `need` and `recipient` on each fleet item (matching what the `--at` form shows), `need_kind`, `option` and `meaning` on each `questions` element of `report()` (the `koto next` report), the same fields on history entries, and a top-level `limits` list on the fleet read naming each run whose open needs waiting on a person pass twenty. Older untyped questions keep reading as `need_kind: "ask"` with every earlier field unchanged. If the Phase 0 baseline (release build, two 50-session trees with 200 questions each, three runs) passes one second, the local scan is bounded to tree members and the holders of records aimed at them, as `Index::bounded` already does.

**Acceptance Criteria**:

- [ ] Each item of `koto decisions open --person owner --at <session>` carries `need`, `recipient`, `need_kind` and, for a need raised with options, `options` (each with `label`, `meaning` and any `description`); an untyped question's item carries `need_kind: "ask"` and no `options`, and every field it carried before this step is unchanged against recorded output.
- [ ] `koto decisions open --person owner` and `koto decisions open --at <session>` list the same `need_kind` and `options` for the same need as the fleet item does.
- [ ] Two unrelated trees, each a parent and a child with one open need each: reading from the first tree's parent lists exactly that tree's two needs and neither of the second's; reading from the first tree's child lists only the child's; a need addressed to another person is not listed.
- [ ] The fleet read's top level carries `limits`, an empty list when no run has more than twenty open needs waiting on a person; a run reopened or written past twenty (planted in the store, since the write path refuses the twenty-first) gets exactly one entry `{session, open, limit: 20}`, with `session` the run's newest session and `open` its count from `open_to_person`. The read still lists every item and refuses nothing.
- [ ] The read keeps `{v, items, unread}` alongside `limits`, and `--format text` still exits 2.
- [ ] `koto next`'s report lists each raised question with `need_kind`, and an answered one with the answer's `option` and `meaning` when the answer gave them.
- [ ] `koto decisions history` and `koto decisions show` print `need_kind`, `options`, and the answer's `option` and `meaning` when present; an older question and answer print as before.
- [ ] The step's `summary.md` records the Phase 0 baseline time; when it passes one second, the local scan is bounded and the read's items are unchanged by the bound.

**Check**: Run `cargo test --test decisions_question_test --test fleet_tree_read_test --test decisions_history_test` and see new tests pass that raise an ask with options, an action, a check and a review, plus one untyped question, and compare each read form's `need`, `recipient`, `need_kind` and `options` per item; plant a run past twenty and see one `limits` entry with the right `session` and `open`, and an empty list for a store at or under twenty; build two unrelated trees and see the scoped read list only one, with another person's need excluded; and diff an untyped question's item against recorded pre-change output. Then run `cargo test` and see the existing read, history and cost tests pass.

**Dependencies**: Step 2

**Files**: `src/decisions/fleet.rs`, `src/decisions/questions.rs`, `src/decisions/history.rs`, `src/decisions/standing.rs`, `docs/guides/cli-usage.md`, `plugins/koto-skills/skills/koto-user/references/command-reference.md`, `tests/decisions_question_test.rs`, `tests/fleet_tree_read_test.rs`, `tests/decisions_history_test.rs`

### Step 4: a session with no workflow reads its own needs with koto decisions raised

**Goal**: A session that raised needs, with or without a workflow, can read what became of each of them without `koto next`. A new read `koto decisions raised <session> --format v1` reuses `report()`'s run walk (the session plus `chain::run_predecessors`) and `resolve()`, with no citation filter and every state, and prints `{v, session, needs: [...]}`. Each element carries `identity`, `session`, `id`, `question` and `need_kind` (plus `options` for a need raised with them, through the shared `add_need_fields`), and a `state` from the closing entry `resolve()` puts in effect: `open` when none; `settled` for an `answered` entry (a person's or an addressee session's) or the raiser's own `settled` close; `withdrawn` for the raiser's `withdrawn`. A closed need adds `closed_at`. An answer that chose an option adds `option` and `meaning`, with the answer's `decider` and the same `reading` `koto next`'s report gives (verified on this host, or the remote reading). A raiser's own `settled` close, a withdrawal and a free-text answer carry no option or meaning. Step 3 left `report()` and `decisions show` carrying `need_kind`, `option` and `meaning`, and history printing the option and meaning recorded on the answer; this read takes its option and meaning from the same source `report()` uses, so the two never disagree for one answer. The read uses the local store only and never writes, locks or calls the network.

**Acceptance Criteria**:
- [ ] `koto decisions raised <session> --format v1` prints `{v, session, needs}`; each element carries `identity`, `session`, `id`, `question`, `need_kind` and `state`, and `options` when the need was raised with them.
- [ ] One run raising an ask with options, an action, a check, a review and one untyped question lists all five: the untyped one as `need_kind: "ask"` with no `options`, and each in the state its record puts it in.
- [ ] A need with no closing entry reads `open` with no `closed_at`; one answered by option reads `settled` with `closed_at`, `option`, `meaning`, `decider` and `reading`; the raiser's own `settled` close reads `settled` with no option or meaning; a withdrawn need reads `withdrawn` with `closed_at` and no option or meaning; a free-text answer an older koto accepted (planted in the store) reads `settled` with no `meaning`.
- [ ] An answer this host can't verify carries the same `reading` `koto next`'s report gives for it, and a cited answer still lists (no citation filter).
- [ ] The successor of a superseded session lists both sessions' needs; naming the predecessor lists only its own.
- [ ] A session that raised nothing prints an empty `needs` and exits 0; an unknown session exits non-zero with an error; `--format text` behaves as the other `decisions` v1-only reads do.
- [ ] `koto next`'s `questions` report is unchanged: same elements, same citation rule.
- [ ] `docs/guides/cli-usage.md` and the koto-user command reference document the command, its fields and the local-store limit.

**Check**: Run `cargo test --test decisions_raised_test` and see new tests pass that raise the five needs in one run, close them by option, by free text (planted), by the raiser's own settle and by withdrawal, and compare each element's `state`, `closed_at`, `option`, `meaning`, `decider` and `reading`; supersede a session and see the successor list both sessions' needs; read a session that raised nothing and see `{"needs": []}` with exit 0. Then run `cargo test` and see the existing `koto next` report, question and history tests pass.

**Dependencies**: Step 3

**Files**: `src/decisions/questions.rs`, `src/cli/mod.rs`, `src/cli/decisions.rs`, `docs/guides/cli-usage.md`, `plugins/koto-skills/skills/koto-user/references/command-reference.md`, `tests/decisions_raised_test.rs`

### Step 5: the release suite fails when the scoped read or the needs read passes its time bound

**Goal**: The cost the design states for the needs reads is enforced in release builds. A new `tests/needs_cost.rs` builds, through the binary, a store of two unrelated 50-session trees holding 200 open needs each (all four kinds plus untyped questions, waiting on `person:owner`, some answered by option, some withdrawn) and times three consecutive runs of `koto decisions open --person owner --at <root>` against 2 seconds, checking each run lists the intended count. It also times `koto decisions raised <session>` (step 4's read) on a session of that store holding needs in every state, against the same 2-second bound, checking the count and states. `tests/questions_cost.rs` adds the `--person --at` form against its existing 5-second bound at 1,000 sessions. Debug builds run the same code on a smaller store and check counts only, as the sibling cost tests do. Under the cloud backend against `support/fake_s3.rs`, a child whose bucket read stalls is named in the scoped read's `unread` while the reachable needs still list, and the read returns within the existing deadlines.

**Acceptance Criteria**:
- [ ] `tests/needs_cost.rs` times the scoped read three times in a row on the two-tree store and fails when any run passes 2 s in a release build; each run lists exactly the intended items and only the reading tree's needs.
- [ ] The same test times `koto decisions raised` on a session of the store against 2 s and checks its count and each need's `state`.
- [ ] `tests/questions_cost.rs` times `decisions open --person owner --at <top coordinator>` on its 1,000-session store against 5 s and checks the count.
- [ ] The two-tree store holds one run past twenty open needs (planted, since the write path refuses the twenty-first), and every timed scoped read lists it in `limits` with its count while still listing every item.
- [ ] Debug builds run both on a smaller store and assert counts only.
- [ ] A fake-bucket test shows a stalled child named in `unread` while the reachable needs still list.
- [ ] `scripts/ci/release-suites.list` builds `needs_cost` in `release-test-binaries` and runs it in the release suite beside `questions_cost`.

**Check**: Run `cargo test --release --test needs_cost -- --nocapture` and `cargo test --release --test questions_cost -- --nocapture` and see each timed read print a time under its bound and the tests pass; run the fake-bucket test and see the stalled child in `unread` with the reachable needs listed; run `cargo test` and see the debug runs pass.

**Dependencies**: Step 4

**Files**: `tests/needs_cost.rs`, `tests/questions_cost.rs`, `scripts/ci/release-suites.list`, the fake-bucket test file (`tests/fleet_tree_read_test.rs` or a new one beside it)

### Step 6: an ask reaches a person only with a tied attempt and its context, problem, question, recommendation and alternatives

**Goal**: koto refuses, at the person boundary, an ask that skipped the decision or arrived half-formed (DESIGN-typed-needs Decision 6). `decisions record --kind escalate` with a `person:*` recipient, and `decisions readdress --to person:*`, check two parts before writing anything. First, a tied attempt: for an ask, check or review need (an `escalate` with no `need_kind` counts as an ask), `basis` names an attempt (a `judgment` with `result: undecided`) recorded in the raiser's own run (the raiser, the sessions it continues and those that continue it, as `src/decisions/attempts.rs` resolves a citation), no later than the raise and not reversed; on a readdress, the readdressing session cites its own attempt tied to the question. A raise without one exits 2 on field `basis` with code `attempt_required`. Second, a shaped ask: `context`, `problem` and `question` are each a non-empty single paragraph (no blank line), and there are at least two options, each with a non-empty `reason`; the first option is the recommendation. For a typed need the parts live in the need file (`context`, `problem`, and `reason` on each option beside `label` and `meaning`, parsed by `parse_need` in `src/decisions/body.rs`), and koto writes them into the packet it builds; an untyped ask must carry a `packet` subject and its parts are read from that packet: at the raise when the packet is already stored, otherwise at the `decisions content write` that stores it, which refuses content missing a part for an ask addressed to a person (shirabe records the escalate before it writes the packet). A missing or empty part exits 2 with code `ask_incomplete`, naming the part (for example `options[1].reason`). Session-to-session raises and readdresses are exempt from both parts. An `action` need, and an untyped `escalate` whose shirabe `need` subject names something other than `decision` (shirabe sets `decision` on every question it raises), are exempt from the attempt but still need the shape. Both refusals write nothing.

**Acceptance Criteria**:
- [ ] `decisions record --kind escalate` to `person:*` for an ask, check, review or untyped escalate with no `basis`, or a `basis` naming another session's attempt, a decided or reversed attempt, or an attempt recorded after the raise, exits 2 with `attempt_required` on field `basis` and writes nothing.
- [ ] The same raise with a tied undecided attempt but a missing or empty `context`, `problem` or `question`, a multi-paragraph part, fewer than two options, or an option with no `reason` exits 2 with `ask_incomplete` naming the part, and writes nothing; an untyped ask with no `packet` subject is refused on `subject.packet`; for an untyped ask whose packet is stored after the raise, `decisions content write` of content missing a part is refused with `ask_incomplete` and stores nothing.
- [ ] A raise carrying both parts succeeds, and the packet koto builds for a typed need carries `context`, `problem`, the question and each option's `reason`, recommendation first.
- [ ] `decisions readdress --to person:*` applies the same two checks, the attempt being the readdressing session's own attempt tied to the question.
- [ ] A raise or readdress to `session:*` needs neither part; an `action` need and an untyped escalate with a `need` subject other than `decision` need the shape but no attempt; one with `need=decision` needs both.
- [ ] Earlier steps' tests and fixtures that raise to a person gain an attempt and the parts, and `cargo test` passes. This includes step 5's `tests/needs_cost.rs` (its `Store::raise` and `need_of_kind` are the one place every typed raise to `person:owner` is built; the records it plants through `plant` bypass the write path and need no change), the typed raises in `tests/fleet_tree_read_test.rs`'s stalled-child test, and `tests/questions_cost.rs`; the release cost tests still pass under their bounds.
- [ ] Shirabe's raise order still works: an untyped escalate to `person:owner` with a tied attempt and a `packet` subject is accepted before its packet exists, and the well-shaped `decisions content write` that follows is accepted.
- [ ] `tests/decisions_ask_shape_test.rs` covers each refusal and each exemption.
- [ ] `docs/guides/cli-usage.md` and the koto-user command reference document the two refusals, their codes and the exemptions.

**Check**: Run `cargo test --test decisions_ask_shape_test` and see each refusal exit 2 with its code and field or part and leave the store unchanged, and each exemption succeed. Run `cargo test` and see every earlier test pass with the attempts and parts added. Run `cargo test --release --test needs_cost --test questions_cost -- --nocapture` and see the reads stay under their bounds.

**Dependencies**: Step 5

**Files**: `src/decisions/body.rs`, `src/decisions/attempts.rs`, `src/decisions/packets.rs`, `src/cli/decisions.rs`, `docs/guides/cli-usage.md`, `plugins/koto-skills/skills/koto-user/references/command-reference.md`, `tests/decisions_ask_shape_test.rs`, and the existing tests that raise to a person (among them `tests/support/question_env.rs`, `tests/needs_cost.rs`, `tests/fleet_tree_read_test.rs`, `tests/questions_cost.rs`, `tests/decisions_question_test.rs`, `tests/decisions_typed_need_test.rs`, `tests/decisions_typed_answer_test.rs`, `tests/decisions_raised_test.rs`, `tests/decisions_readdress_test.rs`)

Notes from step 5: `answered_by_option`'s doc comment in `tests/needs_cost.rs` names `kind` and `label` parameters the function doesn't take; fix it when that file is touched. A full debug `cargo test` run in parallel showed `workflows_surface::materialize` lib tests failing on a HOME race; they pass serially and are untouched by this plan.

## Implementation Sequence

The steps run in order. Step 4 depends only on step 1, so it can run beside
steps 2 and 3; step 5 waits for step 3, which fixes the read the bounds time. Step 6 runs
last: it changes what every earlier step's tests raise to a person, so it
updates them once they are all in place.
