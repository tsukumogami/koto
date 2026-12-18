---
schema: plan/v1
status: Active
execution_mode: single-pr
split_mode_source: none
tracking_level: none
upstream: docs/designs/DESIGN-wo5-owner-settles.md
milestone: "Owner settles a need through a program"
issue_count: 6
---

# PLAN: Owner settles a need through a program

## Status

Active

## Scope Summary

A program acting for the owner settles an open typed need with `koto
decisions answer <raiser> <id> --by person:<handle> --program <name>
--option <label>`. koto refuses the call from an agent session, records the
settlement in the raiser and counts it on this host, and every read reports
who settled: `person`, `person-program` or `session`. The raiser's own
settle gains `--option`, with its cost asserted in the release suite. All
six issues land in koto; none needs a change in another repository. Issue 1
can start now; the rest wait on koto pull request 997 (typed needs).

## Decomposition Strategy

**Horizontal.** The design changes existing code along stable layers (the
decider shape, the reader's counting predicate, the CLI write path, the
cost tests, the docs and skills), and its own phases already order them, so
issues follow those layers rather than a stubbed end-to-end slice. The
first end-to-end behaviour arrives with Issue 3. The work lands in one pull
request; the cost cases are split from the settle change so each can be
reviewed on its own.

## Issue Outlines

### Issue 1: feat(decisions): add the shared agent-caller test and the program field on the person decider

**Complexity**: testable

**Goal**: Add `Observed::agent_signal()` as koto's one definition of "this call comes from an agent session", rebuild the `decider_missing` check on it, and add the optional `program` field and the `program` surface value to the person decider.

**Acceptance Criteria**:

- [ ] `Observed::agent_signal() -> Option<&'static str>` exists and returns `Some("harness")` when `harness` is set, `Some("anchor")` when only `anchor` is set, and `None` when neither is set. When both are set it returns `"harness"` (harness is checked first).
- [ ] Unit tests cover the PRD's R8 cases through `Observed::from_env` or a hand-built `Observed`: a valid harness identifier gives `harness`; a store-held anchor with no harness identifier gives `anchor`; a harness identifier that is empty, or is `abc def`, gives no signal; an anchor variable naming an anchor the store doesn't hold gives no signal.
- [ ] `KOTO_AGENT_ID` and `KOTO_RUN_MODE` alone, with neither signal, give `None`; a test shows this.
- [ ] The `decider_missing` check in `resolve()` calls `agent_signal()` rather than testing `harness` and `anchor` itself, and every existing `resolve()` test passes unchanged: with `--by` absent and no signal it still refuses `decider_missing`, and with either signal it still resolves the session decider.
- [ ] `Decider::Person` gains `program: Option<String>`, serialized with `skip_serializing_if = "Option::is_none"` and `#[serde(default)]`. A person decider with no program serializes byte-for-byte as it does today, which an existing fixture or test asserts.
- [ ] A person decider with `surface: "program"` and `program: "<name>"` round-trips through serialize and parse with both values intact.
- [ ] A fixture entry carrying the new field and `surface: "program"` is parsed by the previous release's reader shape (a decider type without the field, no `deny_unknown_fields`), and the test checks it parses without error and yields no `Person` verified answer.
- [ ] The shared `--surface` flag still refuses `program`: `koto decisions record --by person:<handle> --surface program` exits 2 and writes nothing, so only the later program route can write that surface.
- [ ] `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` pass, and the `doc_names` test passes.
- [ ] Must deliver: `Observed::agent_signal()` with the `harness` and `anchor` return values (required by <<ISSUE:3>>).
- [ ] Must deliver: `Decider::Person.program` and the `program` surface value in the reader crate, with the old-reader fixture (required by <<ISSUE:2>>, which counts and reports on them, and <<ISSUE:3>>, which writes them).

**Dependencies**: None

**External**: none; this issue does not need koto pull request 997.

### Issue 2: refactor(decisions): split counting a person's answer from reporting who settled

**Complexity**: testable

**Goal**: Split "does a person's answer count" from "who does a read say settled" by adding `counts_as_person` and `settled_by` in the reader crate and switching every counting and reporting site to them, with no new write path.

**Acceptance Criteria**:

- [ ] `counts_as_person(index, backend, answer)` exists in the reader crate's `decisions/questions.rs` and replaces every call to `verified_person` at the counting sites: `judge_closing`, `person_answer_held`, `settle_basis`, `verified_held`, `person_in_effect`, `person_winner`, `gone_question_answer`, and the callers in `src/decisions/precedent.rs`, `src/decisions/attempts.rs` and `src/decisions/questions.rs`. `grep verified_person` finds no caller outside the predicate itself.
- [ ] `counts_as_person` returns true for a verified prompt answer exactly as `verified_person` did, and for an `answered` answer with surface `program`, an option and no prompt only when this host's `koto-verified-here` note has a matching line. It returns false for the same entry with no note line, with a note line whose seal doesn't match (another host id, or the line copied from another session directory), with a prompt present, with outcome other than `answered`, or with a session decider.
- [ ] `settled_by(entry)` returns `person` with reading `verified` or `attested` for a prompt or typed answer, `person-program` with reading `program` and the program's name for a program answer, and `session` for a session's answer or settle. A program answer never yields `person` or a verified or attested reading, whatever its program name (for example `terminal`).
- [ ] The questions report in `koto next`, history's `reading()`, the entry JSON of `koto decisions show` and `koto decisions list`, the precedent and attempts reviews, and `koto decisions raised` all take settled-by and reading from `settled_by`; the hard-coded `verified` readings in them are gone.
- [ ] The reads that key on a prompt being present or on another helper, which a search for `verified_person` misses, also take settled-by and reading from `settled_by` or count through `counts_as_person`: the reader crate's session feed (`session_questions.rs` `in_effect`, which derives a reading only when a prompt is present, and its own `session_questions/standing.rs` `verified_in`), which is what a desktop client reads; `src/decisions/attest.rs` `person_verified` and its callers in `history.rs`, `questions.rs` and `fleet.rs`; `fleet.rs` `unverified_answers`, which skips any answer without a prompt; and `src/decisions/standing.rs` `entry_json`, which reads `verified` only when a prompt is present. A test over one hand-built program-answer fixture asserts every one of them reports `person-program` with reading `program`, and that none reports it with no reading, as `verified`, or as a remote answer.
- [ ] `koto decisions list --decider person` includes `person-program` entries, each carrying its `settled_by`; `--decider session` includes neither person value. Tested on a hand-built fixture.
- [ ] For a hand-built program-answer fixture with a note line, a need waiting on a person reads closed in `judge_closing`, counts toward the limit of twenty, is accepted as a settle basis, and keeps its raiser through cleanup. With the note line removed, the need reads open and the entry reads `person-program`, not counted.
- [ ] The existing test suite passes with no edits to existing assertions (`cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check`), showing prompt and typed answers behave as before.
- [ ] Must deliver: `counts_as_person` and `settled_by` public in the reader crate, usable from `src/cli/decisions.rs` (required by <<ISSUE:3>>).

**Dependencies**: Blocked by <<ISSUE:1>>

**External**: koto pull request 997 (typed needs) merged. It uses the `program` field on the person decider from Issue 1.

**Landed by Issue 1 (on the shared branch)**: `Decider::Person` in `koto-session-reader/src/decisions/decider.rs` carries `program: Option<String>` (serde default, skipped when unset), and the crate exports `PROGRAM_SURFACE` ("program"). `src/decisions/decider.rs` has `Observed::agent_signal()` with the named values `SIGNAL_HARNESS` and `SIGNAL_ANCHOR`. Nothing writes a program answer yet, so this step's fixtures are hand-built bodies (the `program_answer()` helper in `koto-session-reader/src/decisions/questions.rs` tests is one: answer with surface `program`, program `owner-app`, an option and no prompt). Its existing test `a_program_answer_is_no_verified_person_answer` passes only because the fixture has no prompt; this step's `counts_as_person` tests must key on the program surface and on the host note line, with and without it.

**Check**: `cargo test -p koto-session-reader decisions::questions` and the new program-answer fixture test over every read site listed above report `person-program` with reading `program`; `git grep -n verified_person` lists only the predicate's own definition and its use inside `counts_as_person`; `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and the full suite (`scripts/run-tests.sh`) pass with no existing assertion edited.

**Files**: `koto-session-reader/src/decisions/questions.rs`, `koto-session-reader/src/session_questions.rs`, `koto-session-reader/src/session_questions/standing.rs`, `src/decisions/precedent.rs`, `src/decisions/attempts.rs`, `src/decisions/questions.rs`, `src/decisions/attest.rs`, `src/decisions/history.rs`, `src/decisions/fleet.rs`, `src/decisions/standing.rs`, `src/cli/decisions.rs`, plus tests beside them.

### Issue 3: feat(cli): add the program route to koto decisions answer

**Complexity**: critical

**Goal**: Add `--program <name>` to `koto decisions answer` so a caller with no agent signal settles an open need by option, recorded as the owner's act through a program and refused for any agent caller.

**Acceptance Criteria**:

- [ ] A stand-in program with neither agent signal settles an open ask raised by a session with a workflow in one command; `koto decisions show` reports closed, settled-by `person-program`, handle, program name, option, the need's meaning and a time no earlier than the command's start.
- [ ] The same stand-in settles an action need raised by a session with no workflow; `koto decisions raised <session>` reports state `settled`, the option, meaning `done`, settled-by `person-program` and the program name.
- [ ] A need raised by a niwa-dispatched worker (its `NIWA_` variables, a dispatcher anchor variable, unattended run mode) and one raised by a hand-started session are each settled by the same command; the two records differ only in session name and id, need id and identity, and times. The record is identical with every `NIWA_` variable set and unset.
- [ ] A missing label, an unknown raiser and an unknown need id each exit 2 with the store byte-identical before and after.
- [ ] Exit 2 with the store unchanged for each of: an unoffered label; the offered label in different case; the offered label with a trailing space; a need with no options; a closed need; a withdrawn need; a need waiting on a session; a need waiting on another person; a handle differing only in case. The error names the field at fault.
- [ ] Passing a meaning to the route is a usage error (exit 2). `--program` conflicts with `--prompt`, `--typed`, `--in`, `--text` and `--outcome`; `--option` accepts `--typed` or `--program`.
- [ ] One need of each kind (ask, action, check, review) and each `need` value (decision, credential, reserved-step) is settled through the route.
- [ ] Names of 129 bytes, empty, holding a newline, DEL, U+202E, U+2066, U+200B, U+200E, U+2060, U+FEFF, U+2028, a tag character, or all whitespace are refused on field `program` with the store unchanged; a caller with an agent signal and an invalid name is refused on field `harness` or `anchor`, not `program`, since the agent check runs first; a 128-byte name is accepted and read back byte for byte.
- [ ] With a valid harness identifier the route exits 2 with `field` `harness`; with an anchor the store holds and no harness identifier, `field` `anchor`; both messages name the person-answer route and the raiser's own settle, and neither names an environment variable. Nothing is written and the need stays open. Harness identifier empty or `abc def`, or an anchor the store lacks, settles.
- [ ] After the settle of an ask, the raiser's terminal tick isn't held, the owner gate doesn't list it, a raiser at the limit of twenty can raise one more, and a raiser's settle citing it as basis is accepted.
- [ ] The raiser and its newest successor past a supersede fence are rung; the answer is written into the successor in that case. A raiser with no wake reads the settlement in `koto decisions raised`; a cleanup run afterwards doesn't remove the raiser.
- [ ] Two simultaneous program settles of one need, and one program settle against the raiser's settle as it exists before Issue 4 (`--outcome settled` with free text and no `--option`, which a need with options still accepts until Issue 4 refuses it), each leave exactly one recorded settlement and one closed-need refusal, over 20 repetitions of each pair. A second program settle, and that raiser's settle after a program settle, are refused as closed on field `id` with the store unchanged. Issue 4 repeats the raiser pair with `--option`.
- [ ] For a need with options, a later prompt or typed answer after a counted settlement is refused as closed; a plain question keeps the replacement rule.
- [ ] The three sites that assumed an `answered` answer never sits in the asker's session (the handler's top refusal, `holds_of`, `gone_question_answer`) each have a test.
- [ ] On a fresh home with no `koto owner trust` and no configuration file, the route settles a need and `koto decisions raised` reports it, under the local backend and the cloud backend's test double. The previous release lists the session without an unreadable entry and reads the need open.
- [ ] The raiser's settle takes the `typed-question <identity>` marker in the route's order and re-checks under it that the need has no settlement: the race pair above fails if the settle skips the marker or the re-check, and a test asserts the settle's output and exit code are otherwise unchanged for a need with no options (required by <<ISSUE:4>>).
- [ ] Must deliver: the route's success output and a store holding a counted program answer, reusable as fixtures for the timing cases (required by <<ISSUE:5>>), and the final flag, refusal fields and success shape (required by <<ISSUE:6>>).
- [ ] `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` and `cargo test --test doc_names` pass.

**Dependencies**: Blocked by <<ISSUE:1>>, <<ISSUE:2>>

**External**: koto pull request 997 (typed needs) merged.

**Landed by Issues 1 and 2 (on the shared branch)**: `Observed::agent_signal()` in `src/decisions/decider.rs` returns `SIGNAL_HARNESS` or `SIGNAL_ANCHOR`; the reader crate's `Decider::Person` has `program` and the crate exports `PROGRAM_SURFACE`. The reader crate's `decisions/questions.rs` has `counts_as_person`, `counts_as_person_in`, `is_program_answer` and `settled_by`/`SettledBy`, re-exported from `src/decisions/questions.rs`; `src/decisions/attest.rs` `add_settled` writes `settled_by`, `reading` and `program` into a read's object. koto's person readings are `verified` and `remote`: there is no `attested` reading, and `settled_by` reports `person` with `verified` for any person decider that isn't a program, so the route's output takes its settled-by from `settled_by` and never builds one by hand. The counting predicate needs the host note line the prompt route writes (`koto-verified-here`), so the route appends it through the same sealed-line writer the prompt route uses rather than a copy. Step 2's program-answer fixtures put the answer in the raiser's own session; the three sites that assumed an `answered` answer never sits in the asker's session (the refusal near the top of `handle_answer` in `src/cli/decisions.rs`, `holds_of` in `src/decisions/questions.rs`, and the reader crate's `gone_question_answer`) are still unchanged and are this step's. The `typed-question <identity>` marker is the one `handle_answer` takes today for a typed answer.

**Check**: the integration tests for every criterion above pass under `scripts/run-tests.sh`, including the 20-repetition race pairs and the previous-release read; `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test --test doc_names` pass; no existing assertion is edited except where a criterion above changes the behaviour it pins (the prompt or typed answer to a need with options after a counted settlement).

**Files**: `src/cli/decisions.rs` (flags, the program branch, the settle's marker), `src/cli/mod.rs` if the answer flags are declared there, `src/decisions/questions.rs`, `koto-session-reader/src/decisions/questions.rs`, the host-note writer in `src/decisions/attest.rs` or wherever the prompt route writes it, and new tests under `tests/` (for example `tests/decisions_program_answer_test.rs`).

### Issue 4: feat(cli): let the raiser settle a need by option

**Complexity**: testable

**Goal**: Let a raising session settle its own decision need by option with `--option <label>`, recording the option and the need's meaning under the session decider, so an agent's settle reads `session` and shares the program route's check and one-settlement guard.

**Acceptance Criteria**:

- [ ] `koto decisions answer <raiser> <id> --in <raiser> --outcome settled --basis <session>:<id> --option <label>` settles a decision need with an accepted basis; `koto decisions show` reports settled-by `session`, the option, the meaning the need gives for it, and the cited basis.
- [ ] The settle is refused with exit 2 and the store byte-identical before and after for: a label the need doesn't offer; the offered label with different case; the offered label with a trailing space; free text on a need that has options (the free-text settle Issue 3's race test used is now refused); a need waiting on a credential; a need waiting on a reserved step; a basis citing an answer by a person other than the one the need waits on; a basis the existing rule rejects; and a closed need. The error names the field at fault.
- [ ] The settle by option runs under the `typed-question <identity>` marker and re-check Issue 3 added to the raiser's settle (`wait_question_marker` in `src/cli/decisions.rs`, taken when the outcome is `settled`); it adds no second marker or lock path, and the race pairs below fail if the `--option` branch bypasses them.
- [ ] Two settles of one need started at once (the raiser's settle against the raiser's settle, and the raiser's settle against a program-route settle) each end with exactly one recorded settlement and the other refused as a closed need on field `id`; the test repeats each pair 20 times. Issue 3's free-text raiser-versus-program race in `tests/decisions_program_answer_test.rs` moves to `--option`, the one existing assertion this step changes.
- [ ] A counted program-route settlement of another need with the same label is accepted as the basis of a raiser's settle by option.
- [ ] Existing behavior is unchanged for a settle with no `--option` on a need without options (free text, basis rule, output shape); Issue 3's `the_raisers_settle_on_a_need_without_options_is_otherwise_unchanged` and the existing decisions tests still pass.
- [ ] The option check (the "offers no option" refusal and the copy of `option` and `meaning` onto the answer) lives in one helper that the typed answer, the program route and this settle all call; no copy of it is left in `handle_answer` or `handle_program_answer`.
- [ ] A raiser's withdrawal (`--outcome withdrawn`) is re-checked under the marker and lock as a settle is, so a withdrawal racing a program-route answer ends with exactly one of them on record; the race pair repeats 20 times.
- [ ] A typed answer that meets the need's `typed-question` marker held by a settle or a program-route answer waits for it as the settle does, and is then refused as closed on field `id` when the other counted; it is never refused as another typed answer being recorded.
- [ ] The race pairs force the interleave the re-check guards (for example by holding the need's marker from the test while both writers start), so each fails when the under-lock re-check is removed, not only when the marker is.
- [ ] The program route's messages and test names say it answers a need, not that it settles one, so the word `settled` is left to the raiser's own outcome; the closed-need message has one owner (`check_person_open` calls `closed_now`).
- [ ] `koto decisions raised <raiser>` reports state `settled`, the option and the meaning for a need settled this way, from the same fields it reads for a program-route settlement.
- [ ] `--option` on the settle has the same output shape as before plus the option and meaning; one invocation prints one JSON object.
- [ ] Must deliver: the settle by option as a single invocation printing one JSON object, so its time and output size can be asserted (required by <<ISSUE:5>>).
- [ ] Must deliver: the settle's behavior, flags and refusals final, so the CLI guide and skills describe what ships (required by <<ISSUE:6>>).
- [ ] `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, and `cargo test --test doc_names` pass.

**Dependencies**: Blocked by <<ISSUE:3>>

**External**: koto pull request 997 (typed needs) merged, through Issue 3.

It builds on Issue 3's option check, meaning copy, `typed-question` marker handling and closed-need refusal.

**Landed by Issue 3 (on the shared branch)**: `--program` on `AnswerArgs` in `src/cli/decisions.rs`, with `--option` in the clap group shared by `--typed` and `--program` and documented as "With --typed or --program", so this step admits it with `--outcome settled` too (never with a session's `answered` or with `withdrawn`). `handle_program_answer` holds the byte-for-byte option check and the meaning copy: reuse them rather than add a third copy. The raiser's settle already waits on the need's `typed-question` marker through `wait_question_marker` and re-checks the need under its lock, and the `--option` branch runs inside that. A need waiting on a session is refused on field `by` before options are read, the order Issue 3 set. `tests/decisions_program_answer_test.rs` holds the program-answer fixtures and the race helpers (`spawn`, `finish`, `one_winner`) this step can reuse.

**Check**: the integration tests for every criterion above pass under `scripts/run-tests.sh`, including both 20-repetition race pairs; `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test --test doc_names` pass; no existing assertion is edited except the free-text raiser race named above. With this run's verification deferred to hosted CI, the pull request's CI is the build of record for the full suite.

**Files**: `src/cli/decisions.rs` (the `--option` flag constraints and the settle's option branch), `src/decisions/questions.rs` and `koto-session-reader/src/decisions/questions.rs` if `raised` needs the session decider's option and meaning, `tests/decisions_program_answer_test.rs` (the moved race), and new tests under `tests/` (for example `tests/decisions_settle_option_test.rs`).

### Issue 5: test(decisions): bound the cost of an agent's settle and the program route

**Complexity**: testable

**Goal**: Add release-build cases to `tests/questions_cost.rs` that bound the time and output size of an agent's settle by option and of a program-route settle.

**Acceptance Criteria**:

- [ ] A case builds a 100-session store in two trees with 200 open needs and runs the raiser's settle (`--outcome settled --basis <session>:<id> --option <label>`) three times in a row, each within 2 seconds in a release build.
- [ ] A case runs one settle by option on the existing 1,000-session store within 5 seconds in a release build.
- [ ] The same two cases time a program-route settle (`koto decisions answer` with `--program`) against the same 2 second and 5 second bounds.
- [ ] Every timed run asserts standard output is at most 4096 bytes and is one JSON object.
- [ ] Each run also checks the result: the need reads as settled in `koto decisions raised`, with the option label and meaning the run passed, and the open count drops by one. A settle that fails fast with an error does not pass.
- [ ] Time bounds are asserted only when `RELEASE` is true; a debug build runs the same cases on the reduced store and checks results and the 4 KiB size only.
- [ ] The cases run under the local backend, with the cleared-environment list the file already uses.
- [ ] `scripts/ci/release-suites.list` still runs `questions_cost` in the `retention-cost` entry, last, with `--release`; the comment above the entry mentions the settle and program-route cases.
- [ ] `cargo test --release --test questions_cost` and `cargo test --test questions_cost` pass, and `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` are clean.
- [ ] The file's header comment lists the new cases and their bounds.

**Dependencies**: Blocked by <<ISSUE:3>>, <<ISSUE:4>>

It measures the program route (Issue 3) and the settle by option (Issue 4).

**Landed by Issues 3 and 4 (on the shared branch)**: the settle by option is `koto decisions answer <raiser> <id> --in <raiser> --outcome settled --basis <session>:<id> --option <label>`; its text is the label, so it takes no `--text`, and it prints one JSON object (the earlier settle shape plus `option` and `meaning`). The program route is `koto decisions answer <raiser> <id> --by person:<handle> --program <name> --option <label>` and is refused for a caller carrying `CLAUDE_CODE_SESSION_ID` or `KOTO_ANCHOR`, so the timed runs clear both; the file's `CLEARED_ENV` list already does. A settle's basis must be a counted person answer to a need of the same kind: a program-route answer recorded in the same store is the simplest basis to build per run. `tests/questions_cost.rs` already builds the 1,000-session store (`HIERARCHIES`, `build`) and times commands through `Store::run` and `timed`; reuse them and add the 100-session store beside it rather than a new harness. Needs with options are raised through the typed-needs flags the file's existing `escalate` helper doesn't pass, so add a helper for one. The debug-only `KOTO_TEST_MARKER_ARRIVED` seam is not set here.

**Check**: CI's `retention-cost` entry runs `cargo test --release --test questions_cost` and holds the time bounds; the debug suite runs the same cases for results and size. With this run's verification deferred to hosted CI, the pull request's CI is the build of record; locally only `cargo check --all-targets` runs.

**Files**: `tests/questions_cost.rs`, and the comment above the `retention-cost` entry in `scripts/ci/release-suites.list`.

### Issue 6: docs(decisions): document the program route and update the koto skills

**Complexity**: simple

**Goal**: Document the program route and the raiser's settle by option in the CLI guide, state the route's limits, and bring the koto-user, koto-adhoc and koto-author skills in line with the new flag, settled-by values and agent refusal.

**Acceptance Criteria**:

- [ ] `docs/guides/cli-usage.md` under `decisions answer` documents the route `koto decisions answer <raiser> <id> --by person:<handle> --program <name> --option <label>`, the flags it conflicts with (`--prompt`, `--typed`, `--in`, `--text`, `--outcome`), the name rule (1 to 128 bytes, no control, bidirectional or zero-width characters), and the refusal fields (`harness`, `anchor`, `program`, `option`, `by`, `id`).
- [ ] The same guide section states the three R15 limits in plain sentences: a `person-program` settlement records that a caller without agent signals settled the need for the person; it carries no harness evidence; it does not stop an agent that removes the agent signals from its own environment. A check that greps the section for each of the three statements finds all three.
- [ ] The guide states the residual risk as the design words it: the boundary is "a caller that carries neither signal", which includes a harness that sets no session id, a sandbox that strips it, and an install without koto-skills.
- [ ] The guide documents the reach limit (counts on the recording host only; another machine reads it as an uncounted `person-program` entry and the need as open), that a counted settlement makes a later prompt or typed answer to a need with options refuse as closed, and the raiser's settle by option with `--option`.
- [ ] The guide's reads documentation lists the settled-by values `person`, `person-program` and `session`, the reading `program`, and that `koto decisions list --decider person` includes `person-program` entries and `--decider session` does not.
- [ ] `plugins/koto-skills/skills/koto-user/`, `koto-adhoc/` and `koto-author/` each get a recorded assessment of the two maintenance questions (broken contracts, new surface). koto-user and koto-adhoc gain the `--program` flag, the settled-by values and the agent refusal (an agent is refused on field `harness` or `anchor` and uses a prompt or typed answer, or its own settle by option with an accepted basis); koto-author is updated where it describes person answers.
- [ ] Each skill's `evals/evals.json` gains at least one eval covering the new surface (an agent must not call the program route; a program route call reads as `person-program`), and `scripts/run-evals.sh koto-user`, `koto-adhoc` and `koto-author` each exit 0 with every eval graded.
- [ ] `cargo test --test doc_names` passes with no new entry in `tests/doc_names.allow`.
- [ ] The PR description carries the eval results table in the format CLAUDE.md gives.

**Dependencies**: Blocked by <<ISSUE:3>>, <<ISSUE:4>>

**Landed by Issues 3 to 5 (on the shared branch)**: the program route's messages say it answers a need; `settled` belongs to the raiser's own outcome. The raiser's settle takes `--option <label>` with `--outcome settled` (never with `--text`, since the settle's text is the label), and a free-text settle of a need that has options is refused on field `option`. A withdrawal and a typed answer now wait on the need's `typed-question` marker like a settle and a program answer, and whichever writer loses a race is refused as closed on field `id`. `koto decisions raised` reports `settled_by`, `option` and `meaning` for a need settled by option. `tests/questions_cost.rs` holds the settle and program-route cost cases. Read the flags' help in `src/cli/decisions.rs` (`AnswerArgs`) and the refusal fields in `handle_program_answer` and `handle_answer` rather than this plan's wording, which predates the code. The guide and the three skills describe that surface, the new `raised` fields included.

**Check**: `cargo test --test doc_names` runs in the pull request's CI, the build of record while this run's verification is deferred, and locally only `cargo check --all-targets` runs. The evals run with `scripts/run-evals.sh` (it builds nothing), and their results table goes into the step's summary for the PR description.

**Files**: `docs/guides/cli-usage.md`, `plugins/koto-skills/skills/koto-user/`, `koto-adhoc/` and `koto-author/` (their `SKILL.md`, references and `evals/evals.json`).

## Implementation Sequence

**Critical path:** Issue 1, then Issue 2, then Issue 3, then Issue 4, then
Issues 5 and 6. Each layer builds on the one before, and all six land in
one pull request, so the path orders commits rather than merges.

**Parallelization:** Issue 1 needs nothing from koto pull request 997 and
can start at once. Issue 2 starts when 997 has merged. Once Issue 4 is
done, Issues 5 and 6 can be worked in parallel.

**Recommended order:** 1, 2, 3, 4, then 5 and 6.
