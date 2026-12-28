---
schema: plan/v2
status: Active
execution_mode: single-pr
split_mode_source: none
tracking_level: none
upstream: docs/designs/DESIGN-usage-stability-levels.md
milestone: "Stability levels for classifier uses"
step_count: 14
---

# PLAN: Stability levels for classifier uses

## Status

Active

## Scope Summary

Each use of the classifier in a koto workflow gets a level, `stable` or
`experimental`, and each user a setting for the levels they accept: `stable` (the
default), `experimental` or `none`. A stable use is asked and may act. An
experimental one is asked only on the `experimental` setting, is recorded beside
the agent's decision and never acts. All of them together add 2,000 ms to a
command at most. Ending an extraction command normally fits into that;
a loaded machine can take longer. A use without a level counts as experimental. Old settings keep working and never let
more through than before.

The work is done when every acceptance criterion of
`docs/prds/PRD-usage-stability-levels.md` holds, not only those written out below,
and that needs the second plan named under Decomposition Strategy.
R-numbers in the steps point there. It ships with no use marked stable, and it
doesn't raise the minimum koto version of any project. Leaving a state with `koto
next --to` stays without a mark in the exported records.

## Decomposition Strategy

Walking skeleton. Step 1 takes a workflow with a stable and an experimental
question, and a check with one criterion of each level, from template source
through the compiled form, the setting, the one rule, the provider call, routing
and the exported record, with the real binary against a local stand-in for the
provider. Step 2 makes everything that names no level, and every old setting, safe
on that path. Each later step adds one behaviour. Tests and reference pages go with
the step whose behaviour they cover, and step 13 checks the documentation as a
whole.

The parts aren't safe alone, so all steps land in one pull request. Until step 8 no
experimental question is asked on any setting, and until step 9 no experimental
criterion. An experimental answer never acts at any point.

**One part has a plan of its own.** Writing a trial's record into the session's
log, in the same write as the tick's own event, isn't in this plan. It
builds on the first part of koto#1199 (koto#1366) and on koto#1319. Both are on
`main` and merged into this branch, so it can be planned against that code. It's
built only after koto#1368, whose way of cutting off a half-written line it uses.
Until it's built, koto asks trials and keeps no record of them. So nothing with the
`experimental` setting can be released without it, and step 14, the final sample
run, waits for it. Both plans land in one pull request, which stays a draft until
then.

| Steps | Requirements of the PRD |
|---|---|
| 1, 2 | R1 to R5, R7 (when a run reaches it), R9, R10 to R16, R24 (first record), R31 |
| 3, 4 | R17; R1, R6 to R9 |
| 5 | R28, R29 |
| 6 | R23 (a stable answer that didn't act), R24 to R26, R30 |
| 7 | R20 (ending a command) |
| 8, 9 | R4, R9, R11, R18, R19, R23 to R25 |
| 10, 11 | R18, R20 to R23 |
| 12 | R26, R27 |
| 13 | R30 to R32 |
| 14 | R2, R5, R10, R11, R15, R28, R29, and every criterion of the PRD read once more |

## Steps

### Step 1: a stable use acts on a run and an experimental one is not asked

**Goal**: With a classifier key and nothing else set, `koto next` asks a question marked `stability: stable` and lets its confident answer route the run, and it leaves a question marked `stability: experimental` to the agent without a request. A criterion that names `stable` blocks its state on a fail, and one that names `experimental` isn't asked. This crosses the whole path once: template source, compiled form, `KOTO_CLASSIFIER_STABILITY`, the one rule that joins setting and level, the provider call, routing, and the exported journal record. It runs on one small workflow: `review` holds the stable question `verdict` (`proceed`, and `stop` marked `never`) and leads to `scope`, which holds the experimental question `size` (`small`, `large`) and leads to `work`. `work` has one `decider-check` with a stable criterion `reasons` and an experimental criterion `tone`.

In this step a use without a level keeps today's behaviour. The setting is read only from `KOTO_CLASSIFIER_STABILITY`, and it is `stable` when that isn't set.

**Acceptance Criteria**:

- [ ] With a key, and with both `KOTO_CLASSIFIER_STABILITY` and `KOTO_DECIDER` unset, one `koto next` on the workflow sends exactly one request, and its body holds the question `verdict` and not `size`. A `proceed` answer at 0.95 takes the run out of `review`, and the command returns with the run waiting in `scope`. The same run with `KOTO_CLASSIFIER_STABILITY=stable` gives the same request count and states. Without a key no request is sent and the run waits in `review`. (R1, R4, R10, R11)
- [ ] With `KOTO_CLASSIFIER_STABILITY=experimental`, and separately with only `KOTO_DECIDER=auto`, the workflow gives the same requests, states and responses as on `stable`. `size` and `tone` are in no request, and nothing the stand-in has ready for them acts. (R4)
- [ ] A state that holds a stable question beside an experimental one, or beside one without a level, doesn't compile, and the message names both questions. So no request for a stable question can carry another one along. An experimental question beside one without a level does compile, and with `KOTO_DECIDER=auto` the request then holds only the one without a level. (R9)
- [ ] In the first criterion's run with nothing set, the response at `scope` asks the agent for `size` and shows the question and the descriptions of `small` and `large`. The session log has no consultation for `scope`. When the agent submits `small`, the run moves to `work` and the request count is still one, although the stand-in had a confident `large` ready. (R4, R11)
- [ ] In `work`, one `koto next` sends one request, and it asks about `reasons` and not `tone`. A fail holds the state with a finding that names `reasons`, and a pass lets the run go on. When the call fails twice, the run waits for the agent, and `koto decider answer` accepts an answer for `reasons` and refuses one for `tone`. In a state whose check holds only an experimental criterion, the extraction command doesn't run and the state goes on. (R1, R4, R9, R11)
- [ ] When the stand-in answers `stop` at 0.95, the run stays in `review` and waits for the agent. A `proceed` at 0.85, below the default threshold of 0.9, does the same. Each case sends one request, and a second `koto next` on the same visit sends no more. The agent's own `proceed` then moves the run on. (R5, R7)
- [ ] A confident stable answer doesn't act when its transition breaks a safety rule that shows only at run time. Three templates that compile, each reaching its target through `evidence.verdict: present`, leave the run in `review` after one request: the target is terminal, the target needs confirmation, or the transition also tests a gate. A fourth template of the same shape, with an ordinary target and no gate, does route. (R7)
- [ ] With `KOTO_CLASSIFIER_STABILITY=none` and a key, no request is sent and the run waits for the agent in `review`, then in `scope`. `KOTO_DECIDER=off` with a key and the new variable unset gives the same result. In both runs the response at `review` still shows the descriptions of `proceed` and `stop`, and the log and the journal hold no consultation. (R10, R11)
- [ ] After the first run the exported run journal holds one `decider_consulted` record, for `verdict`, with `koto.classifier.stability` equal to `stable` and `koto.decider.answer` equal to `proceed`. The record of a `stop` that didn't act and of a `proceed` below its threshold also says `stable`. `cargo test --test run_journal_doc_test` passes, so the journal's reference page names the new attribute. (R24)
- [ ] `koto template compile` accepts the workflow, and in its compiled JSON each of the two questions sits under `classifier` with its level and has no `decider` key. In the check, `reasons` and `tone` are under `levelled` with their levels and `criteria` holds neither. `stop` has `never: true`, and no levelled use has a `mode`. (R1, R29)
- [ ] With `stability: beta` in the `decider` block or on a criterion, `koto template compile` exits non-zero and its message names both `stable` and `experimental`. An empty value and `Stable` with a capital fail the same way. (R1)
- [ ] An existing template that names no level compiles to the same bytes, and so to the same template hash: `cargo test --test compat_baseline_test` passes and no file under `tests/fixtures/compiled-snapshots/` has changed. With a key and `KOTO_DECIDER` unset, a question without a level still causes no request, and a check whose criteria name no level is still left out: its extraction command doesn't run and its state goes on. With `KOTO_DECIDER=auto` the question's `auto` answer still routes, as today. (R3)
- [ ] A caller's `KOTO_CLASSIFIER_STABILITY` doesn't reach the evals' koto or a script run through `scripts/without-session-env.sh`: `scripts/run-evals_test.sh` and `cargo test --test verification_map_env` pass, each with a case for it.

**Check**: Run `cargo test --test classifier_stability` (a new test file, `tests/classifier_stability.rs`). It starts the real `koto` binary in a throwaway home against the local stand-in in `tests/support/decider_stub.rs`, and drives the two-question workflow from `koto init` to `work`. Look for one passing test per case above. The main one must show one request, for `verdict`, the states `review`, `scope`, `work` in that order, a fail on `reasons` holding `work`, and a journal line in `_run_journal.jsonl` holding `"koto.classifier.stability":"stable"`. The `none` and `KOTO_DECIDER=off` runs must each show zero requests. The repository's cargo settings force `KOTO_DECIDER=off` for every test, so the default-setting runs must remove that variable from the command, and `KOTO_CLASSIFIER_STABILITY` too, and set only the key and the stand-in's address.

**Dependencies**: None

**Files**: `koto-session-reader/src/template/`, `koto-session-reader/src/decider/`, `src/template/compile.rs`, `src/template/types.rs`, `src/config/resolve.rs`, `src/engine/decider.rs`, `src/cli/decider_port.rs`, `src/cli/check_evaluator.rs`, `src/cli/decider_answer.rs`, `src/cli/next_types.rs`, `scripts/run-evals.sh`, `scripts/without-session-env.sh`, `src/telemetry/`, `docs/reference/run-journal.md`, `docs/reference/session-feed.md`, `tests/support/decider_session.rs`, `tests/classifier_stability.rs`

### Step 2: an old setting, a repository's file or a use without a level never lets more through

**Goal**: Someone who upgrades with an old setting, an old template or a repository's file gets no request and no acting answer they didn't have before. A use without a level counts as experimental, `off` and `shadow` mean `none`, `auto` means `stable`, a repository can only lower the setting, and `koto config` shows the setting in effect.

One limit holds until later steps: experimental uses, named or not, aren't asked on any setting before step 8 for questions and step 9 for criteria.

**Acceptance Criteria**:

- [ ] A test written before any code change shows that with a key and an old `shadow`, set in the environment and then in the user's file, the stand-in gets no request, no answer acts and the response equals that of a user who opted out. It covers a question with every answer in `auto` and no level, a `veto` criterion without a level, a stable question and a stable criterion. The step's report quotes its failure on the code step 1 left, at least one request each for the question and the criterion without a level, and says whether the stable cases failed too. (R15, R16)
- [ ] With a key and the setting `stable`, whether by default, from the new setting or from an old `auto`, a question without a level isn't asked, whatever modes its answers have. A check without a level isn't asked either: its extraction command doesn't run, it holds nothing, and the state moves on as if the check weren't declared. The stable question and the stable criterion of step 1 are still asked and still act. The same holds on `experimental` and on an old `auto` for an unnamed question with every answer `auto` and an unnamed `veto` criterion: no request, the extraction command doesn't run, and nothing is routed or held. (R2, R3, R4)
- [ ] Each of the 28 rows of the table under "Old settings" in the PRD has its own test, named after its row. Each sets the places as the row says, with the repository's file trusted. `koto config get classifier.stability` prints the row's result, and `koto next` on a stable question makes one request unless the result is `none`, and then makes none. (R10, R15, R16)
- [ ] For every pair of a user's setting (unset, `none`, `stable`, `experimental`) and a repository's (the same four), the result is the lower one, with an unset user counting as `stable` and an unset repository lowering nothing. Each pair is read with `koto config get classifier.stability` and by the request count on a stable question. An `api_key`, `endpoint` or `timeout_ms` in the repository's file is still ignored with today's warning. (R12)
- [ ] For every pair of new values in the environment and in the user's file, the environment's wins, read the same two ways. A misspelled new value in the environment gives `none` and no request, also beside `experimental` in the user's file. (R10, R13)
- [ ] A repository's file saying `none` that the user hasn't trusted changes nothing: `koto config get classifier.stability` prints the user's setting. After `koto config trust` it prints `none`. After another edit of the file it prints the user's setting again until the file is trusted once more. (R12)
- [ ] A misspelled value as the only setting gives `none`, for the new and the old setting, in the environment, the user's file and the repository's file. `koto next` then prints exactly one warning about it, which names the variable or the file and the allowed values and doesn't contain the value. A value of the wrong type, a `decider` or `classifier` entry that isn't a table, and a variable that isn't Unicode do the same. (R13, R15)
- [ ] `KOTO_CLASSIFIER_STABILITY=` and `KOTO_DECIDER=`, empty or only spaces, give the same result as not setting them, with no warning. This holds with nothing else set and with a value in the user's file. (R13, R15)
- [ ] `koto config set classifier.stability <value>` writes the repository's file, and with `--user` the user's. Any value but the three is refused with a message naming them, and the file stays as it was. `unset` removes the key. `get`, `list` and `list --json` agree on the setting in effect: `stable` with nothing set, `none` with only an old `decider.mode = "shadow"`, and `stable` with only a repository's `experimental`. `list` still shows no `decider` table when none is set, and `koto config get decider.mode` still prints `shadow` after that value was set. (R14)
- [ ] The template koto ships and every fixture template with a `decider` block or a `decider-check` cause no request with a key and each of no setting, `off`, `shadow` and `auto`. Each run is shown to reach the state that holds the use, so a run that stopped earlier can't pass. (R31)
- [ ] Every fixture template without a level compiles to the bytes and hash it had. No existing file under `tests/fixtures/compiled-snapshots/` changes. (R3)
- [ ] Existing tests keep their assertions, with two changes allowed: a test about an old `shadow` now expects no request, and a recorded mode that was `shadow` may now be `never`. Question tests that relied on `auto` name `stability: stable`, with `never` as the only mode. Those that relied on `shadow` only to have a question recorded use a stable question whose returned answer is `never`. Tests that set `shadow` only to switch the client on, such as the fixture runs in `decider_report` and those in `decider_client` and `decider_proxy`, use `stable`. Those whose subject is an old `shadow`, on the user's or the repository's side, now expect no request. Tests that need a check to be asked or to block name `stability: stable` on its criteria. A test whose subject is a trial itself is marked ignored with the reason "needs experimental uses to be asked", and step 8 or 9 takes the mark off. None is deleted.
- [ ] Each existing test that now needs `stability: stable` is listed in the pull request with that reason. Nothing else about it is weaker: its difference shows only the level, the mode it replaces and the setting, and no assertion is removed or loosened beyond the two changes above. The list also gives the number of ignored tests in each file, and apart from those the whole suite passes. (R4)
- [ ] `test/compat/decider-checks-v0_14_1.sh` and `test/compat/decider-v0_12_2.sh` pass against their old binaries.
- [ ] `scripts/decider-live-smoke.sh`, which exports `KOTO_DECIDER=shadow` today, sets `KOTO_CLASSIFIER_STABILITY=stable` instead. The script is run with a wrapper as its koto argument, which notes the `KOTO_DECIDER` and `KOTO_CLASSIFIER_STABILITY` it receives, points koto at the stand-in and starts the real one. Every report command is accepted and the stand-in counts requests. Only the script's own check that the default endpoint was used fails. With the old line the same run is refused. The workflow that runs it starts on pushes to `main`, so a pull request wouldn't show the break. (R27)
- [ ] On the default setting, with a key and no use marked stable, the classifier adds no delay. `stable_setting_with_no_stable_use_waits_for_nothing` runs a workflow with an experimental and an unnamed question, a check with an experimental criterion and one with an unnamed criterion. It runs twice, with `decider.lock` free and with it held by another process. Each run is shown to reach both questions and both checks, and the agent answers the questions. Both runs count no request and leave no marker file, which each extraction command would write. In the held run every `koto next` returns before the lock is released. As a control, the same workflow with every use marked stable does send requests and write the markers when the lock is free. The two runs with `KOTO_CLASSIFIER_STABILITY=none` give the same result as on the default. (R2, R10, R11)

**Check**: First run the test from the first criterion alone on the code step 1 left, and see it fail on a request count of 1 where 0 is expected. After the change:

- `cargo test --test classifier_setting` passes. It lists 28 tests named after the rows, and holds the tests for old `shadow`, trust, misspelled and empty values, and the shipped and fixture templates.
- `cargo test --test decider_config`, `cargo test --test decider_consult` and `cargo test --test project_config_trust` pass.
- `cargo test --test compat_baseline_test` passes, and `git status --short tests/fixtures/compiled-snapshots` prints nothing.
- `cargo test --test decider_check_run`, `decider_ledger`, `decider_report`, `decider_rules`, `decider_client` and `decider_proxy` pass. In the whole suite the newly ignored tests are only those listed in the report.

Then walk through `koto config` from the repository root. Run the built program and not `cargo run`, because `.cargo/config.toml` sets `KOTO_DECIDER=off` for everything cargo starts:

```bash
cargo build
BIN="$PWD/target/debug/koto"; H="$(mktemp -d)"; P="$(mktemp -d)"
k() { (cd "$P" && env -i PATH="$PATH" HOME="$H" "$BIN" "$@"); }
k config get classifier.stability                      # stable
k config set --user decider.mode shadow
k config get classifier.stability                      # none
k config set --user classifier.stability experimental
k config get classifier.stability                      # experimental
k config set classifier.stability stable               # the repository's file
k config get classifier.stability                      # stable
k config set classifier.stability beta; echo "$?"      # refused, names the three values, not 0
k config unset classifier.stability
k config list                                          # classifier.stability is experimental
```

Each command gives the result in its comment, and `$P/.koto/config.toml` holds no `stability` line at the end.

**Dependencies**: Step 1

**Files**: `src/config/mod.rs`, `src/config/resolve.rs`, `src/config/validate.rs`, `src/engine/decider.rs`, `src/cli/mod.rs`, `src/cli/decider.rs`, `src/cli/check_evaluator.rs`, `src/cli/decider_port.rs`, `koto-session-reader/src/decider/stability.rs`, `tests/classifier_setting.rs`, `tests/decider_config.rs`, `tests/decider_consult.rs`, `tests/decider_client.rs`, `tests/decider_proxy.rs`, `tests/run_journal_checks_test.rs`, `tests/decider_check_run.rs`, `tests/decider_check_fixtures.rs`, `tests/decider_ledger.rs`, `tests/decider_report.rs`, `tests/decider_rules.rs`, `tests/decider_units_next.rs`, `tests/decider_units_fallback.rs`, `tests/run_journal_golden_test.rs`, `tests/support/decider_session.rs`, `test/compat/decider-v0_12_2.sh`, `test/compat/decider-checks-v0_14_1.sh`, `test/compat/fixtures-decider-checks/`, `scripts/decider-live-smoke.sh`, `docs/guides/cli-usage.md`

### Step 3: koto says once when a key is set and the classifier is off

**Goal**: Someone who set a key and gets no classifier learns why. With `none` in effect and a key set, a `koto next` that reaches a state holding a use prints one line on standard error. It says that the key isn't used, names the place that turned the classifier off and says what to change there. Nothing else prints that line.

A use is a question with a `decider` block or a criterion of a `decider-check`, whatever its level. One without a level whose modes are all `off` doesn't count, because no setting would make koto use the key for it. On `none` the checks are taken out of the template before the run starts, so the states that hold a use have to be read before that. The line is about the settings only: requests, states, the response on standard output and the exit code stay as they are.

**Acceptance Criteria**:

- [ ] With a key and `none` in effect, `koto next` on a state holding a use prints exactly one line about it on standard error, and it begins with `warning: `. Shown for a stable, an experimental and an unnamed question, and for a check with one criterion of each kind. Standard output, the exit code, the state reached and the request count of zero are the same as without a key. (R17)
- [ ] The line names what gave the `none`: `KOTO_CLASSIFIER_STABILITY`, `KOTO_DECIDER`, `classifier.stability` or `decider.mode`, and for a file whether it is the user's or the repository's. When an old setting gave it, the line says so and names the new setting. This is checked for each row of the table under "Old settings" in the PRD whose result is `none`, and for a new `none` in each of the three places. When a new setting gave it, no old one is mentioned: row 6, an old `auto` in the environment beside a new `none` in the user's file, names the user's file. When the user's own setting and the repository's both give `none`, the line names the user's. The other rows print no such line. (R15, R16, R17)
- [ ] The advice works. For each of those rows and places, a test makes the change the line asks for and runs `koto next` again on a stable question. The result is a request, or a line that names another place; the same line never comes back. The sample line in the design fits the user's file only. For `KOTO_DECIDER=off` the line says to remove or change that variable, because no new setting beside it helps. For `KOTO_DECIDER=shadow` it names `KOTO_CLASSIFIER_STABILITY`, because the user's file doesn't lift it. When the repository's file is the cap it names that file and not the user's. (R16, R17)
- [ ] A misspelled value that gives `none` keeps its own warning, and the line about the key stands beside it: two lines in all, neither with the value in it. The line about the key doesn't call a misspelled old value `off`; it names the place without a value. The tests in `tests/classifier_setting.rs` that expect one warning for a misspelled value, a value of the wrong type or a variable that isn't Unicode now expect exactly one of each kind, and so does `the_warning_is_printed_once_per_invocation` in `tests/decider_consult.rs`. (R13, R17)
- [ ] The line is printed at most once per command. A `koto next` that goes through two states with a use and stops in a third prints it once, and so does one that starts in a state without a use and reaches one with a use, also when it leaves that state again in the same command. The state a command starts in counts as reached, and so does every state it enters, with `koto next --to` too. A second command prints the line again. (R17)
- [ ] Nothing is printed about it by a `koto next` that reaches no state with a use, also when another state of the template holds one; without a key; with a key koto can't send, which has its own warning; on `stable` and `experimental`, with or without a use; by a `koto next` whose only uses on the way are unnamed ones with every mode `off`; and by `koto status`, `koto init`, `koto template compile`, `koto config get`, `koto config list` and `koto decider report`. (R17)
- [ ] The line never contains the key, the endpoint, or a value that isn't one of the known words. A test sets a recognizable key and endpoint in each place and looks for them in both outputs.
- [ ] The part of `docs/guides/cli-usage.md` on the setting says briefly when the line appears, what helps in each place, and that removing the key is the other way to stop it.

**Check**: `cargo test --test classifier_setting` passes, with a test for each criterion above; the tests of the new line fail on the code step 2 left, and the report quotes one such failure. `cargo test --test decider_config`, `cargo test --test decider_consult`, `cargo test --test decider_ledger`, `cargo test --test decider_check_run` and `cargo test --test doc_names` pass, and no assertion of an existing test changes except in the tests the fourth criterion names. A helper in `tests/classifier_setting.rs` that counts warnings may leave the new line out, if every test that uses it with a key set also counts that line exactly. Then run the built program, not `cargo run`, on a small workflow whose first state holds a stable question, in a throwaway home with a made-up key and `decider.mode = "shadow"` in the user's file. The endpoint is the local stand-in. The report quotes the line. After `koto config set --user classifier.stability stable` the same command prints no such line and the stand-in counts one request.

**Dependencies**: Step 2

**Files**: `src/config/resolve.rs`, `src/config/mod.rs`, `src/cli/mod.rs`, `src/cli/check_evaluator.rs`, `tests/classifier_setting.rs`, `tests/decider_consult.rs`, `docs/guides/cli-usage.md`

### Step 4: a template whose level can't do what it says doesn't compile

**Goal**: An author who writes `stability: stable` can rely on it. Every answer they left able to act has a route it can take, and anything else is refused when the template compiles, with a message that says what to write instead. Every refusal about levels has a test and an entry in the error reference.

Four refusals are already in the code: an unknown level, a mode beside a level, a state that mixes stable questions with others, and a stable answer whose route breaks a safety rule. This step adds `E-CLASSIFIER-NEVER-ACTS` for a stable question, and completes the tests, the messages and the reference for all five. The new rule is checked on the compiled form beside the others, so a compiled template read from the cache gets the same check. Experimental and unnamed questions and all criteria are outside it.

**Acceptance Criteria**:

- [ ] A stable question with an answer that isn't marked `never` and that no conditional transition accepts doesn't compile. The message has the code, the state, the field and the answer, gives the reason, and says to mark the answer `never`, add a transition for it, or call the question experimental. An unconditional transition doesn't count as accepting it, because an answer never acts through one. A test shows that at run time too. (R8)
- [ ] A transition whose `when` doesn't name the field counts as accepting every answer, one that reaches the field as `evidence.<field>` included. Templates with such a route compile, as long as at least one transition that accepts the answer breaks no safety rule. When each one breaks a rule, the answer can never act and the template is refused, with a message that names the rule and the target. An answer that turns out at run time to match no transition, or more than one, still goes to the agent. A `when` that names the field accepts an answer only as the engine compares them, by type: on a boolean field `ready: true` accepts the answer `true`, and `ready: "true"` accepts none. A test shows the second refused, and shows at run time that the answer doesn't take that route. The safety rules keep counting both forms. (R7, R8)
- [ ] A stable question whose every answer is `never` doesn't compile, and the advice is to call it experimental. When the template also has the first problem or a broken safety rule on another question, one error is reported and it is a correct one. (R8)
- [ ] A stable answer that can route to a terminal state, to a state whose action needs confirmation, or along a `when` that also tests a gate doesn't compile, each with its own test. The message names the rule and the target and says to mark the answer `never` or call the question experimental. With `never`, or on an experimental question, each of the three compiles, as long as another answer of the stable one can act. (R7)
- [ ] `off`, `shadow` and `auto` beside each level are refused on a question, and `shadow` and `veto` beside each level on a criterion: ten cases. Each message says to remove the mode, that `stable` lets the use act and `experimental` doesn't, and for a question that a single answer is kept from acting with `never`. `never` beside each level compiles. (R6)
- [ ] A state with a stable question and an experimental or an unnamed one doesn't compile; an experimental and an unnamed one together do; a check may mix all three kinds. (R9)
- [ ] An unknown level is refused on a question and on a criterion, and the message names both allowed ones. (R1)
- [ ] A compiled template that breaks the new rule is refused when it is loaded, with the same code.
- [ ] A template without a level compiles to the same bytes and hash as before, and its messages don't change. (R3)
- [ ] `docs/reference/error-codes.md` has an entry with an example for `E-CLASSIFIER-STABILITY` and for `E-CLASSIFIER-NEVER-ACTS`, each example being what koto prints, and its entry for `E-DECIDER-FLOOR` covers stable answers.
- [ ] Tests and fixtures that hold a stable question with only `never` answers get one answer that can act, or another way to be asked without acting, such as a confidence under the threshold. Each keeps its subject, no assertion gets weaker and none is newly ignored. An expected value that only repeats how an answer is declared, such as its recorded mode or a hash, may follow the changed answer. When a test is about an answer that must not act, that answer stays `never` and another one becomes able to act. The summary lists each with what changed.

**Check**: The new tests for the first and third criteria are run once before the rule exists and fail because the template compiles; the report quotes one. Then `cargo test --test classifier_stability`, `cargo test --test decider_declarations`, `cargo test --test decider_check_compile`, `cargo test --test decider_consult`, `cargo test --test decider_ledger`, `cargo test --test decider_report`, `cargo test --test run_journal_checks_test`, `cargo test --test error_code_reference_test` and `cargo test --test doc_names` pass, and so does each script under `test/compat` whose fixture changed. With the built program, `koto template compile` is run on one template per new refusal, and the report quotes both messages.

**Dependencies**: Step 3

**Files**: `src/template/types.rs`, `src/template/compile.rs`, `koto-session-reader/src/template/types.rs`, `tests/classifier_stability.rs`, `tests/decider_declarations.rs`, `tests/decider_consult.rs`, `tests/decider_ledger.rs`, `tests/decider_report.rs`, `tests/support/decider_session.rs`, `test/compat/fixtures-decider-checks/decider-checks.md`, `test/compat/fixtures-decider-checks/decider-units.md`, `docs/reference/error-codes.md`

### Step 5: no older koto asks a use that names a level

**Goal**: Somebody with an older koto, a key and the old setting `auto` never sends a request for a use that names a level, and never has a run steered by one. They either get a compile error that names the unknown key, or koto drops the block without a word, or it goes on with a newer koto's session as if the use weren't there. Until now that came from reading the older code. This step runs the released binaries.

One script does it for four releases, 0.12.2, 0.13.0, 0.59.1 and 0.63.0, against the loopback stand-in, whose request log is what counts. It runs in the release suites like the other compatibility scripts. The hosted checks install the old releases and run it against each of them; nobody installs one on a developer's machine for this step. Only the newest one, if it's the koto installed there anyway, can be used for a run by hand. In every template with a stable question, each answer that isn't `never` has a route that accepts it and breaks no safety rule, and at least one answer may act, or this branch's koto refuses it. It changes nothing in `src/`; if a binary does something else than the DESIGN says, the step stops and reports it.

**Acceptance Criteria**:

- [ ] `scripts/ci/floor-koto.sh` knows 0.13.0, 0.59.1 and 0.63.0, each pinned to its tag's commit and to the installer checksum already recorded there, which is compared with `git show <tag>:install.sh`. If a newer release exists when this step runs, that one takes the place of 0.63.0. (R28)
- [ ] With a key, `KOTO_DECIDER=auto` and the stand-in's address, each of the four gets a template with a level on a question and one with a level on a criterion, for both levels. None sends a request, and the stand-in counts the ones it refuses too, such as one with a wrong key. 0.59.1 and 0.63.0 refuse all of them, and the error names `stability`. 0.13.0 refuses the ones with a question. 0.12.2 compiles the ones with a question to the same result as without the block and lets the agent answer; what it and 0.13.0 do with the ones that hold a check is written down as it is. (R28)
- [ ] 0.59.1 and 0.63.0 continue sessions that this branch's koto started, once with `KOTO_DECIDER=shadow` and once with `auto`. The sessions between them hold a stable question, an experimental question, and a stable and an experimental criterion. No request holds any of these uses, the log gets no `decider` evidence for them, and the agent takes each session to its end. (R29)
- [ ] In those sessions a use without a level is still asked as before: an unnamed question beside an experimental one on the same state, and an unnamed criterion beside a stable and an experimental one in the same check. The body of each request, which the stand-in keeps, holds the unnamed use alone. On `auto` its answer acts, on `shadow` it's only recorded. With the same key, address and setting, each older release that knows the setting also sends exactly one request for a template with an unnamed question alone, and this branch's koto one for the stable question on its default setting. So an empty log means something. (R29)
- [ ] A session that this branch's koto left waiting at a stable check, because the verdict was a fail, passes that check on 0.59.1 and 0.63.0 without a request, whether the check's command succeeds or fails there. (R29)
- [ ] Both read the log of such a session with `koto status` and report the state this branch's koto reports, one in which this branch's koto has already asked a stable question included. (R29)
- [ ] The script has a self-test in the manner of the others. At least these three changes must make it fail: the level taken off a question, the level taken off a criterion, and a stand-in that nothing reaches.
- [ ] The old binaries, the home, the store and the ledger are throwaway ones, no request leaves the machine, and the output names no path of it.
- [ ] The release suites run the script and its self-test for each version in an entry that installs its own release, so that no file under `.github` changes, and the pinned names in `scripts/ci/run-suites_test.sh` follow.
- [ ] The child's summary holds the script's output for each version, ready for the pull request, and says which release is the lowest that refuses a question with a level, with the last one that drops it silently. By reading the tags these are 0.13.0 and 0.12.2; the hosted run shows whether that holds. Step 13 takes the guide's sentence from there.

A log that holds a record of a use that wasn't asked in time isn't covered here, since no step has written one yet; step 14 runs the script again with one.

**Check**: On the pushed head, the hosted `release-suites` job passes, and its log shows the new script, clean and with `--self-test`, for 0.12.2, 0.13.0, 0.59.1 and 0.63.0, and `test/compat/decider-v0_12_2.sh` and `test/compat/decider-checks-v0_14_1.sh` too, since the stand-in changes. Before the push, the new script passes by hand with `KOTO_FLOOR_BIN` set to an installed 0.63.0, a throwaway home and no store settings, and `bash scripts/ci/run-suites_test.sh`, `cargo test --test script_koto_env` and `cargo test --test doc_names` pass. The koto installed on the machine isn't changed. Each later step that changes how uses compile or run reads the hosted result of all three scripts before the next step starts. `cargo test --test classifier_setting` runs by hand before every push that adds or changes a fixture, in this step and the later ones: it fails on a fixture with a classifier use that nobody has judged.

**Dependencies**: Step 4

**Files**: `scripts/ci/floor-koto.sh`, `scripts/ci/release-suites.list`, `scripts/ci/run-suites_test.sh`, `test/compat/decider_stub.py`, `tests/script_koto_env.rs`, and a new script with its fixtures under `test/compat`

### Step 6: every exported record of a stable use shows its level

**Goal**: Somebody who reads the exported records can tell a stable use from any other without opening the template, and can compare the classifier's answer with the agent's from the agent's record alone. Six record kinds describe a consultation, a verdict, a handover or an answer. Since step 1 `decider_field` carries `koto.classifier.stability`, and `decider_consulted` does when it's about one question. This step adds it to a `decider_consulted` about several questions and to the other four kinds. It also adds `koto.decider.answer` to `decider_answered`, so a stable answer that didn't act stands beside the agent's own.

Where each kind is written today, all in `src/telemetry/mod.rs`:

| Kind | Written by | Level today | What this step does |
|---|---|---|---|
| `decider_consulted` | `decider_consulted`, for one field through `with_field` | for one field, when the author named one | a use without a level gets `experimental`, and a consultation of several fields carries the level too |
| `decider_field` | the same two functions, for several fields | yes, when the author named one | as above |
| `decider_answered` | `paired`, from the agent's `evidence_submitted` | no | level and `koto.decider.answer`, both from the `FieldConsultation` it pairs with, the answer by `ledger_column` |
| `decider_checked` | `decider_checked` | no | level from a new optional `stability` on the event |
| `decider_fallback` | `decider_fallback` | no | level from a new optional `stability` on the event |
| `decider_check_answered` | `paired`, from the event of the same name | no | level from the `decider_fallback` it answers, as its reason already is |

A consultation of several questions has one level, because the compiler refuses a state that mixes stable questions with others (`E-CLASSIFIER-STABILITY`), and experimental and unnamed ones are both `experimental` in a record. So its `decider_consulted` says `stable` when every field is stable, and `experimental` otherwise. The other keys of a single answer stay on its `decider_field` records, as today.

The two events are built in `src/cli/check_evaluator.rs` (`DeciderFallback` and `DeciderCheck`, one after the other) and appended in `src/engine/advance.rs`; the structs are in `koto-session-reader/src/decider/check.rs`. The new field has the form `FieldConsultation.stability` has in `record.rs`: optional, defaulted when missing, left out when empty. In an event, a use whose author named no level has no `stability`, as in the records of an older koto. Only the export turns that into `experimental`, for a question and a criterion alike (R24).

No setting asks a use without a level yet (`a_use_without_a_level_is_experimental_and_not_asked`), so `experimental` shows up in this step only when the agent answers something an older koto recorded: a consultation or a fallback already in the log at the time of the upgrade. Steps 8 and 9 write new records with that value.

The step adds a field to two payloads and no event type, and the table in the Implementation Sequence says for each event why it is or isn't a session's step. So `src/engine/step_home.rs` stays as it is. `stability` goes inside `payload`; `home_id` and `home_machine` stand beside it on the line. `decider_field` and `decider_answered` are journal records and no events.

The step needs what step 1 landed, and `main` with koto#1319, which is merged. That changed `tests/support/push_fixture.rs`, `tests/run_journal_checks_test.rs` and `docs/reference/session-feed.md`, which this step edits too.

**Acceptance Criteria**:

- [ ] In runs with only a key, each of the six kinds carries `koto.classifier.stability` as `stable` for a stable use: a question alone, two questions on one state (on the `decider_consulted` and on both `decider_field` records), a question the agent then answers, a criterion that passes and one that fails, a criterion handed to the agent, and the agent's answer to it. (R24)
- [ ] For a stable question whose answer is marked `never`, the agent's `decider_answered` holds that answer in `koto.decider.answer`, the agent's own in `koto.decider.agent_answer`, and the level `stable`. With a confidence below the threshold it holds `below_threshold`, with the escape `escape`, and after a failed call `no_answer`. For each, the value equals the one on the consultation's record. (R23)
- [ ] A `decider_consulted` about several questions, none of which names a level, exports `experimental` on itself and on each `decider_field`, and so does one with an experimental and an unnamed question. This is shown on events written by hand, since no setting asks such a question yet. (R24)
- [ ] An answer that acted still writes no `decider_answered`. (R26)
- [ ] On `stable`, an experimental question the agent answers exports no classifier record and adds no classifier attribute to any record of the agent's answer; on `none` no question does. (R23)
- [ ] A consultation and a fallback in the form 0.63.0 writes, without `stability`, are read without error, and written back they give the same bytes. When the agent answers them, `decider_answered` and `decider_check_answered` carry `experimental`. A `decider_check_answered` whose fallback isn't in the log leaves the level out, as it leaves out the reason. (R24, R26)
- [ ] A new test reads a whole session log and a ledger in the form 0.63.0 writes, with a consultation, a check, a fallback and both kinds of answer: `koto status` and `koto decider report` succeed and give the state and the counts expected for them. The fixture's key and names are invented. (R26)
- [ ] Every attribute that existed before keeps its name, meaning and value. In the tests of the journal only the new attributes are added to an expected record; no existing value changes and no assertion gets weaker. The one test that expects an unnamed use to have no level follows the new rule, and the summary names it. (R26)
- [ ] `docs/reference/run-journal.md` lists the level for all six kinds and `koto.decider.answer` for `decider_answered`. It says for each record that holds `koto.decider.answer` whose answer that is: the classifier's, except on `decider_check_answered`, where it's the agent's. Its text on `koto.decider.mode` says what `answer_mode` does: a question without a level is never above `shadow`, whatever mode the template declares and whatever the older settings say. (R24)
- [ ] `docs/reference/signal-contract.md` has a row for `koto.classifier.stability`, adds `decider_answered` to the row of `koto.decider.answer`, and corrects the attribute counts in the kind table and the total for the largest kind. `decision_recorded` carries the level when it stands for an answer to a criterion. The page's version stays `0.1.0` and `schemas/signals/` gets no new file: its first paragraph keeps the draft at that version until it becomes 1.0.0, and the page now says in one sentence that its rule about new names, a minor version for each, applies from 1.0.0 on. (R24)
- [ ] Both pages say that a trial check's verdict is compared with what happened next in the run, not with a decision of the agent, and that this is weaker evidence than a question's. They word it so that it's true before step 9 writes such a verdict. (R25)
- [ ] `docs/reference/session-feed.md` describes the optional `stability` of the `decider_checked` and `decider_fallback` events, and `koto validate-feed` accepts a log with it and one without. Its row for the `mode` of `decider_checked` says what `criterion_mode` does: a criterion without a level is `shadow`, whatever the template's mode and the user's old setting say, and a `veto` on one comes from an older koto. The comment on `CheckCriterion.stability` in `koto-session-reader/src/template/decider_check.rs` says the same.
- [ ] `KOTO_CLASSIFIER_STABILITY` is among the names `tests/support/push_fixture.rs` clears, beside the three `KOTO_DECIDER*` ones, so a value in the developer's shell can't change those tests.
- [ ] `koto.classifier.stability` is the only new exported attribute, and no name this step adds contains "decider". (R30)

**Check**: The new test for the second criterion runs once before the change and fails because `decider_answered` has no `koto.decider.answer`; the report quotes it. Then these pass, each through `scripts/without-session-env.sh` with a throwaway home:

- `cargo test -p koto-session-reader decider`
- `cargo test --lib telemetry`
- `cargo test --test classifier_stability`
- `cargo test --test classifier_setting`
- `cargo test --test run_journal_golden_test`
- `cargo test --test run_journal_doc_test`
- `cargo test --test run_journal_checks_test`
- `cargo test --test decider_check_run`
- `cargo test --test decider_units_fallback`
- `cargo test --test decider_ledger`
- `cargo test --test decider_report`
- `cargo test --test session_feed_contract_test`
- `cargo test --test doc_names`
- `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings`

No test reads `signal-contract.md`, so its rows and counts are compared by hand with the journal's page, and the summary shows the count for each of the six kinds. On the pushed head, the hosted results of `test/compat/classifier-stability.sh`, `test/compat/decider-v0_12_2.sh` and `test/compat/decider-checks-v0_14_1.sh` are read before step 7 starts, because older releases read the events that gain a field.

**Dependencies**: Step 5

**Files**: `koto-session-reader/src/decider/check.rs`, `koto-session-reader/src/template/decider_check.rs` (a comment), `koto-session-reader/src/engine/types.rs` (tests), `src/cli/check_evaluator.rs`, `src/telemetry/mod.rs`, `src/telemetry/tests.rs` (its per-kind lists of allowed attributes and its expected records), `src/decider/ledger.rs` (test helper), `tests/classifier_stability.rs`, `tests/run_journal_checks_test.rs`, `tests/fixtures/run-journal-golden/journal.jsonl` (its `decider_checked` line comes from a stable criterion and gains the level), `tests/support/push_fixture.rs`, `docs/reference/run-journal.md`, `docs/reference/signal-contract.md`, `docs/reference/session-feed.md`, and a new fixture with a 0.63.0 log and ledger

### Step 7: a command that runs past a given limit is ended with what it started, and nothing else is

**Goal**: A later step runs an extraction command inside a limit of 2,000 ms and must not wait longer or leave anything of it behind. This step adds `run_shell_command_within(command, working_dir, limit, env)` to `src/action.rs`, in the form the design gives. Nothing calls it yet but its tests; step 9 is its first caller. It's public, so no warning about unused code follows. One existing thing changes: `descendants` no longer leaves out a process whose first thread has ended while another still runs, so a background run ends that process too.

What it builds on, all in `src/action.rs` unless another file is named:

| Today | What it does | Why the new function can't just use it |
|---|---|---|
| `CliCheckEvaluator::evaluate` in `src/cli/check_evaluator.rs` | the only place an extraction command starts, by `run_shell_command` with the gate's `timeout` (0 means 30 s) | stays as it is: this is the stable path |
| `run_shell_command` | flushes the run records, spawns `/bin/sh -c` in its own process group, waits in whole seconds, then `killpg` with SIGKILL, `child.wait()` and `wait_for_group_exit` for up to 5 s | no SIGTERM, a wait without a bound, up to 5 s after the limit, and on every system it misses a process that left the group |
| `join_reader` | joins the reader thread until the pipe closes | no bound: a command that exits but leaves a process holding its output keeps koto waiting past any limit |
| `run_background_command`, `end_run` | poll, then SIGTERM and SIGKILL to the group and to every descendant, 2 s of grace and up to 5 s more; deliver what a stuck reader has with `deliver` | signals every descendant of koto, so a server below koto would be ended; the waits are too long |
| `reap_orphans` | `waitpid(-1)` until nothing has exited | takes the exit status of any child of the process, also one that isn't the command's |
| `descendants` | reads pid and parent from `/proc/<pid>/stat`, leaves out zombies, empty off Linux | gives no start time, so a reused pid can't be told apart, and no parent, so "below a process on the list" can't be answered |
| `run_action::run` in `src/cli/run_action.rs` | sets `PR_SET_CHILD_SUBREAPER` and never resets it, in a process that only runs one command | `koto next` lives on, so the old value has to be read and restored |

`shell_command`, `spawn_failure`, `spawn_reader`, `deliver`, `append_note` and `CommandOutput` can be used as they are.

How the systems differ: on Linux koto finds processes that left the group through `/proc` and as a subreaper. On macOS it has neither and signals the group only, a limit the PRD accepts.

How it ends a command, from the design:

1. Before the start, on Linux: read the subreaper value, set it, and note whether koto has any descendant. A child that has exited and wasn't reaped yet counts, so koto never takes the exit status another part of it waits for. A leftover of an earlier limited command, described below, doesn't count. A process is remembered by pid and start time (field 22 of `stat`, counted after the last `)`). The start time and parent come from one shared reader of `/proc`; `descendants` keeps its signature, and its result but for the processes named below.
2. While the command runs, and only when something was there at the start, look at regular intervals and remember, by pid and start time, each process seen below the command, below a process remembered earlier, or in the command's group (field 5 of `stat`). A process in the group is the command's even when its parent has exited before the first look. Without this a process that becomes an orphan later can't be told from the server's. When nothing was, every descendant is the command's and no such look is needed. The looks go on after the command has exited while a stream is still open, and those of point 3 remember what they see in the same way. The report says how long one look takes here.
3. The limit has passed when the command is still running, or when it has exited and a stream is still open. Signal the group and each target: SIGTERM at once, SIGKILL from 50 ms on, a new look each time, until two looks in a row find nothing or 100 ms have passed; one reading of `/proc` isn't a snapshot. The command itself is reaped only after the last signal to its group (`waitid` with `WNOWAIT` tells that it has exited), so the group's id can't belong to someone else by then. Processes that have exited and only wait to be reaped, the command among them, don't count as something left. macOS has no `/proc` to tell them apart: there `killpg` with signal 0 is expected to answer `EPERM` for a group of which only such processes are left, so any error means that nothing is left. Nobody has measured this yet; the hosted run shows it.
4. When nothing was there at the start, every descendant is a target. Otherwise a target is the command, whatever is in its group, a child of koto that was remembered under point 2 or is a leftover of an earlier limited command, and everything below one of these. Any other child of koto was there before or is an orphan that may come from one that was: it is left alone, and so is what is below it and not in the command's group. So a process koto adopts from a server's starting script keeps its children, and one that left the command's group before koto saw it can outlive the limit, which the design accepts.
5. Reap by pid the command and every remembered process koto adopted, those of the command's group included; when nothing was there at the start, that's every child koto has now. Never `waitpid(-1)`, and no wait blocks. Then give the readers up to 100 ms more to reach the end of both streams and deliver what they have with `deliver`, without joining a stuck one. Restore the subreaper value on every way out, a failed spawn included.

It doesn't call `telemetry::flush`; it does call `note_command_started`, as `run_shell_command` does. The outcome is `FailureKind::TimedOut` with a note that names the limit in milliseconds, and says so when something was still present at the end.

The design doesn't mention a command that exits in time, with both streams closed, and leaves a process running in the background. That's a normal result, and the process is left alone, as `run_shell_command` does today: the limit is what ends processes, and it hasn't passed. Such a process can become koto's child, and the next command then starts with something already there and the more careful rules.

One command can outrun this: one whose processes leave its group and keep starting the next one and exiting, faster than koto can look. It needn't ignore SIGTERM. A process of it can live past the 200 ms, or exit after koto's last look and stay unreaped until koto ends. koto doesn't wait longer for it. When nothing was below koto at the start, the note says that something was still present, and a test holds that. Beside another process below koto, such as a server, the note can stay silent: koto can't tell such an orphan from one of the server's, and point 4 leaves it alone.

A process counts as exited only when none of its threads is left. `/proc` shows one whose first thread has ended while another still runs as a zombie, with more than one thread in field 20 of `stat`. `descendants` reads the same way, so background runs end such a process too.

A killed process can take a moment to disappear, and the function doesn't wait longer for it. Left like that, it would count as something below koto when the next limited command starts, and that command would get the more careful rules. So the function remembers, by pid and start time, each process of a command past its limit that it couldn't clear away. For the next call it isn't something that was there before. When that call's command passes its limit too, the leftover is ended and reaped with the rest; when the command ends in time, a leftover that still runs isn't signalled and stays remembered. The same pid with another start time is somebody else's process and is left alone. An entry goes once its process is no longer below koto. A process left by a command that ended in time is never remembered, since it may go on running. The design names this as the one exception to sparing what was there before the start.

**Acceptance Criteria**:

- [ ] A command that sleeps for a minute with a limit of 2,000 ms, long enough for a slow machine to start it, returns `TimedOut` not before the limit, with the output it wrote before and the note. How long after the limit it returns is measured on this machine, with 200 ms as the aim. A limit of 300 ms is tested without the output. (R20)
- [ ] On Linux, with nothing below koto at the start, none of these is alive when the function returns: a background child in the group, a grandchild, a process that left with `setsid` and whose parent has exited, one that ignores SIGTERM, and one that does both. (R20)
- [ ] On macOS no process of the command's group is alive, one that ignores SIGTERM included, and the note doesn't say that something is left (`the_group_is_gone_and_the_note_says_nothing_is_left`, which runs on both systems). The test for processes that left the group is Linux only and says why. (R20)
- [ ] A server started below koto before the command, and its child process, are alive afterwards, and so is a child the server starts while the command runs. The command's own group is gone, and so is a process that left the group and was seen below the command before its parent exited. (R20)
- [ ] A server whose starting script was below koto before the command and exits while it runs, so that koto adopts the server, is alive afterwards with its child process. It holds also when the script starts the server only after the command has started, and the server its child after that. (R20)
- [ ] With nothing below koto at the start, for a command whose processes leave its group and keep starting new ones faster than koto can end them, the function still returns in time, and its note says that some of its processes were still present. (R20)
- [ ] A process that left the command's group and whose first thread has ended while another still runs is gone when the function returns, and `run_background_command` ends one too, with a child of it, which it misses today. Each has a test that fails without the change, first sees the process as a zombie with more than one thread, and checks by pid and start time that it's gone, since its command line may be empty by then. (R20)
- [ ] Beside a server, a background child in the command's group whose parent has exited before koto's first look, as in `(sleep 60 &); sleep 60`, is gone and reaped, and the note doesn't say that something is left. (R20)
- [ ] A command that gets SIGTERM and takes 35 ms to remove its own lock file has removed it. That's longer than a SIGKILL sent right after SIGTERM takes to arrive and shorter than the 50 ms koto gives, and the test's comment says so. The test may take up to five tries, of which one must succeed, since a crowded machine may not let the command run in time; a second SIGTERM fails it at once. Against a version that sends SIGKILL right after SIGTERM, the test fails in at least 18 of 20 runs; 19 were measured, without load. The comment says that a run can miss it now and then, and that a slow reading of `/proc` before the kill is the likely reason, not a proven one. (R20)
- [ ] With only an exited leftover of an earlier limited command below koto, a command past its limit is ended as if nothing were there: three processes that left its group and lost their parents before koto could see them are all gone, and the leftover is reaped. With the same pid remembered under another start time, that child is still there and its owner can read its exit status. The test plants the entry and runs in a process of its own, by starting the test program again for this one test, since the function would end the children of other tests in the same process. (R20)
- [ ] A background process left by a command that ended in time is still alive after a later command has passed its limit beside it, which shows that it wasn't remembered. (R20)
- [ ] A command that exits at once but leaves a process holding its output returns `TimedOut` soon after the limit, with what was written; on Linux that process is gone. How long after the limit it returns is measured on this machine, with 200 ms as the aim. Where it lives on (macOS, or an orphan left alone), the stream is marked as truncated.
- [ ] A command that ends in time gives the same exit code, output and failure kind as `run_shell_command`, for success, a non-zero exit, a failed spawn and output over the size limit.
- [ ] Afterwards the subreaper value is what it was, for a value of 0 and of 1, after success, a limit and a failed spawn. No zombie of the command is left below koto when nothing was below it at the start, and beside a server none of a process koto remembered, except when the note says that something was still present; and the exit status of another child of the process can still be read by its owner.
- [ ] A stable check whose extraction command takes three seconds is graded, through the koto binary and the stand-in, and `check_evaluator.rs` still calls `run_shell_command`. (R20)
- [ ] The existing tests of `run_shell_command` and `run_background_command` pass unchanged.

**Check**: The test for the `setsid` process is written first and run once against a version that only signals the group; it fails, and the report quotes it. Then these pass, each through `scripts/without-session-env.sh` with a throwaway home:

- `cargo test --test command_within_limit`
- `cargo test --lib action`
- `cargo test --test background_output`
- `cargo test --test pool_crash`
- `cargo test --test command_output_limits`
- `cargo test --test redaction_test`
- `cargo test --test decider_check_run`
- `cargo test --test doc_names`
- `scripts/check-test-crate-rules.sh`
- `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings`

The new test file runs 20 times in a row without a failure, since it depends on time. This machine shows Linux only. The hosted macOS job runs a fixed list of test files, so `command_within_limit` is added to it, or that job would be green without the macOS criterion; the criterion is read from its output on the pushed head, by the names of the tests that ran.

Two things the tests need. The function looks at every descendant of its process and the subreaper value belongs to the whole process, so two of these tests may not run at once under `cargo test`: a lock as in `tests/background_output.rs`. And every process a test starts ends by itself after a while and is killed by a guard, passed or failed. The 200 ms are measured and reported, not tested: a slow hosted machine would fail such a test. The tests' upper bounds leave plenty of room, or are measured against something that slows down with the machine, and still fail when the function waits for the command or for one of today's waits of several seconds. The lower bound, that nothing is ended before its limit, is strict, and "nothing is left" holds on every try. With 8 busy loops on the tests' 4 cores, 26 runs in a row have no failure.

**Size**: about 280 lines of code and 530 of tests, without blank lines and comments; for code, added lines count. Work stops at 300 lines of code or 540 of tests, or when a file under `src/` besides `src/action.rs` is needed, and the plan's owner is told.

**Dependencies**: Step 6

**Files**: `src/action.rs`, `.github/workflows/validate.yml` (the macOS job's list of test files and the comment above it), and a new `tests/command_within_limit.rs` that includes `tests/support/koto_command.rs`, and for the stable check the stand-in from `tests/support/decider_stub.rs`; `tests/background_output.rs` gets the background run's test

### Step 8: on the experimental setting a question is asked and recorded while the agent decides

**Goal**: With `KOTO_CLASSIFIER_STABILITY=experimental` and a key, `koto next` asks an experimental or unnamed question where it stops for the agent's answer. The states and responses are the ones the agent would get on `stable`, whatever the classifier says. What was asked is held and handed over together with an event `koto next` writes afterwards, so the agent's exported record can show the classifier's answer beside the agent's, or `no_answer`. This step also adds `append_event_with` and its test-only way to write, as the Implementation Sequence describes them.

What it builds on:

| Today | What it does | What changes |
|---|---|---|
| `DeciderPolicy::asks` in `src/engine/decider.rs` | says yes only for a use that may act | also yes for a trial, except a question whose answers are all `off` |
| `consult_at_stop`, same file | asks, appends `decider_consulted`, calls `recorded` on the port, applies a confident answer | for a trial it builds the same record, hands it to the port with the context reads made for it, and returns; it appends nothing and never reaches the code that applies an answer |
| `DeciderPort`, same file, and `CliDeciderPort` in `src/cli/decider_port.rs` | the port and its lock are gone before `handle_next` writes the tick's next event | gains `hold_trial`; what it's given goes to a holder that outlives the port |
| `handle_next` in `src/cli/mod.rs` | writes `SchedulerRan`, `rule_delivered` and `instructions_delivered` after the engine's loop, each with `append_event` | creates the holder and hands it over with the first of these it writes |
| `use_policy` and `answer_mode` in `koto-session-reader/src/decider/stability.rs`, and the pairing of the agent's record | already give a trial its mode, and read the log | nothing but a comment |

How it works:

1. Whether something is a trial is decided on the policy, not on the modes of its answers. All asked questions of a state have the same policy, since the compiler refuses a state that mixes them.
2. A question whose answers are all `off` is left out for itself; another one beside it is still asked. Before the levels existed, koto left out only a state in which every answer was `off`.
3. `hold_trial` takes the events, the visit they were made on, the time of each and the visit's lock. The design's sketch has the same form, because a `context_read` names no visit and the lock has to be kept until the records are handed over.
4. After a trial question the engine's loop always stops, so in this step no held record goes through an append inside the loop. Step 9 adds that.
5. The records go with the first event `handle_next` appends itself. A tick that stops for the agent always writes `instructions_delivered`. The records are lost when the command ends in an error first, and when that append itself fails, which is only a warning today (with the test variable they're written first and stay). The helpers that write before it on their own (a pool wait that's released or settled, a completed batch) aren't changed, and neither are the appends of `koto next --to`, which never asks. Where one of them writes in the same tick, the trial's record stands after that event and keeps its own, earlier time. The design says the same. It changes neither the visit nor the pairing, because none of these events moves the run to another state. Another `koto next` on the same session can move it between the question and the append, and the record then stands in a later visit; the second plan checks for that under the log's lock, and until then nothing is written outside tests.
6. The holder hands its records over once, whatever the result, then writes the local ledger's line for each consultation that was written, and then releases the lock. A dropped record says nothing, or every trial would warn until the second plan is built. A failed one gives one warning on standard error and never fails the command.
7. Until step 9 a trial takes `decider.lock` as a question does today, without waiting for it, and counts towards the same number of calls. Until step 10 it may take as long as the provider's timeout. It keeps that lock until the records are handed over, so the reads in between, which can go to the bucket on a cloud-backed session, now happen under it; the comment in `src/session/mod.rs` that says otherwise is corrected. Another `koto next` on the session meanwhile leaves its question to the agent. Its stable check waits for the lock, but for no longer than `lock_wait_for` allows, and that doesn't count the reads made under the lock after the trial; so until step 9 a trial can leave another command's stable check unanswered as `busy`. Nothing is released between these steps.
8. `append_event_with` takes what `append_event` takes and the held records besides. It gets a default body on the session trait and is passed on by the `Backend` enum. No store has a version of its own yet, so no test can show the passing on: it's checked by reading here, and tested in the second plan with the first real one. It appends the event, answers "dropped" for each held record, and returns the event's own result. In a debug build with `KOTO_TEST_HELD_RECORDS=append` it first appends each record with `append_event`, goes on when one fails, and then appends the event. The choice is made in one function that takes it as a parameter, so unit tests don't set a variable for the whole process. `local.rs` and `cloud.rs` don't change.

**Acceptance Criteria**:

- [ ] On `experimental` an experimental and an unnamed question are each asked once on a visit, in one request when one state holds both. On `stable`, with a key alone and with `KOTO_DECIDER=auto`, neither is asked, and on `none` nothing is. (R3, R9, R11)
  `an_experimental_and_an_unnamed_question_are_asked_together_on_experimental`
- [ ] States and responses are the same on `stable` and `experimental` for a confident answer that differs from the agent's, one below the threshold, a timeout and an error of the provider, for a named and an unnamed question, and the log holds no evidence from the classifier. The unnamed one's answers say `mode: auto`, and the confident answer has a transition that would take it, so nothing but the level keeps it from acting. (R3, R18)
  `a_trial_gives_the_same_states_and_responses_as_stable`
- [ ] A trial changes nothing the agent sees compared with `none` over three ticks, with one request and one consultation. `a_consultation_on_trial_changes_nothing_the_agent_sees` in `tests/decider_consult.rs` runs again and is no longer ignored. (R18)
- [ ] The agent's exported record holds the agent's answer, the classifier's and the level `experimental`, for a named and an unnamed question; after a timeout, and when an input is missing or too large and nothing is sent, it says `no_answer`. The exported `decider_consulted` record of the trial names the level too, and so does each `decider_field` record when one request held two questions. On `stable` and `none` the agent's answer to such a question exports no such record. (R23, R24)
  `the_agents_record_holds_the_trials_answer`
- [ ] A question whose answers are all `off` sends no request on any setting (`all_values_off_makes_no_request`, which exists), and beside one that is asked it's left out of the request. (R3)
  `a_question_switched_off_is_left_out_beside_one_that_is_asked`
- [ ] A stable question is asked, applied and recorded on `experimental` as on `stable`. (R2)
  `a_stable_question_acts_the_same_on_experimental`
- [ ] Without the test variable a trial leaves no `decider_consulted`, no `context_read` for the classifier and no ledger line, the response is unchanged and standard error says nothing about it, and the next tick on the visit asks again.
  `without_a_way_to_write_a_trial_is_dropped_and_asked_again`
- [ ] A trial whose record is missing never reads as an agreement or as not asked. When the run stops at a trial and the tick succeeded, its record is in the log and the ledger before the agent answers, and `koto decider report` counts one consultation with no answer beside it. When the tick ends in an error after the trial, the error is the one from `stable`; after the agent's answer the exported evidence stands without a classifier's answer, the ledger holds no line for the visit, and the report counts neither a consultation nor an agreement, a disagreement or a `no_answer`. The same holds after a successful tick whose record was dropped.
  `a_run_that_stops_at_a_trial_has_its_record`, `a_lost_trial_is_never_counted`
- [ ] With the variable, the context reads stand directly before their consultation, and that directly before the event it was handed over with. Each keeps the time it was made: for the context reads shown with a provider that answers slowly, for the consultation in a unit test of the holder that's given an earlier time. The event's response is the same as without a trial.
  `held_records_come_before_the_event_they_go_with`, `a_held_record_keeps_its_time`
- [ ] A tick that leaves a state with a finished batch and stops at a trial question still records its trial on the same visit, and the agent's record still finds it.
  `a_trial_beside_a_finished_batch_is_still_paired`
- [ ] `append_event_with` returns the event's own error when the event fails, and still appends the event when a held record fails.
  `append_event_with_reports_each_record_and_the_event`
- [ ] With a store that answers written, dropped and failed, only the written record gets a ledger line, the failed one gives one warning, a second append hands nothing over again, and the lock is released after the first.
  `only_a_written_record_reaches_the_ledger`
- [ ] The engine appends nothing for a trial and applies nothing, even for an answer above its threshold.
  `a_trial_is_held_and_never_applied`
- [ ] One run of a release build with the variable set keeps no trial record. The step's report shows it; it isn't a test.

**Existing tests that change**: each of these asserts today that nothing experimental is asked. What they say about responses, about `stable` and about criteria stays as strict as it is.

- `tests/classifier_stability.rs`: `experimental_and_an_old_auto_give_the_same_run_as_stable` (the requests differ on `experimental`, the responses don't; its helper `walk` gets the expected requests as a parameter), `an_experimental_question_beside_one_without_a_level_is_left_out_of_the_request` and `a_use_without_a_level_is_experimental_and_not_asked` (the question is asked on `experimental`, the criterion not before step 9)
- `tests/classifier_setting.rs`: `a_use_without_a_level_asks_nothing_on_any_setting`, split in the same way
- `src/engine/decider.rs`: `only_a_stable_question_is_asked`
- the ten ignored tests: one runs again here; the nine that grade criteria wait for step 9

**Check**: Three tests are seen to fail first, and the report quotes each: `the_agents_record_holds_the_trials_answer` against the code before this step; `a_trial_is_held_and_never_applied` and `without_a_way_to_write_a_trial_is_dropped_and_asked_again` against a version that has `hold_trial` but doesn't call it and appends the record in the loop, as for a stable use; and `a_trial_is_held_and_never_applied` once more against a version that evaluates with the modes a stable use would have and applies the answer. Then these pass, each through `scripts/without-session-env.sh` with a throwaway home:

- `cargo test --lib decider`, `--lib trial` and `--lib session::`
- `cargo test --test <name>` for `classifier_stability`, `classifier_setting`, `decider_consult`, `decider_client`, `decider_check_run`, `decider_rules`, `run_journal_checks_test`, `doc_names` and every other test file that uses `tests/support/decider_session.rs`
- `scripts/check-test-crate-rules.sh`
- `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings`
- one `cargo build --release` for the last criterion

`Harness::koto()` in `tests/support/decider_session.rs` sets `KOTO_TEST_HELD_RECORDS=append`; the test that shows the dropping removes it, and a test file that builds its own command sets it itself. Comments that become untrue are corrected: on `asks` and in `tests/decider_consult.rs`, that an experimental question is never asked; in the header of `src/cli/decider_port.rs`, that no round trip happens under the lock and that the ledger line follows the engine's append. The three koto skills are read against the diff.

**Size**: about 210 lines of code and 620 of tests, without blank lines and comments; for code, added lines count. Work stops at 270 lines of code or 750 of tests (raised from 600, because the tests for a lost trial were added after the step was sized), or when a source file that isn't listed is needed, and the plan's owner is told.

**Dependencies**: Step 7

**Files**: `src/engine/decider.rs`, `src/cli/decider_port.rs`, a new `src/cli/trial.rs`, `src/cli/mod.rs`, `src/session/mod.rs`, `koto-session-reader/src/decider/stability.rs` (a comment), `docs/guides/cli-usage.md` (the paragraph that says an experimental use isn't asked on any setting yet), `tests/support/decider_session.rs`, `tests/classifier_stability.rs`, `tests/classifier_setting.rs`, `tests/decider_consult.rs`

### Step 9: on the experimental setting an experimental criterion is graded and recorded, also beside a stable one

**Goal**: With `KOTO_CLASSIFIER_STABILITY=experimental` and a key, `koto next` grades the experimental and unnamed criteria of each state it reaches, beside the gates and not as gates. The states and responses are the ones the agent would get on `stable`. Each criterion leaves its verdict, or the reason for none, in the log, the exported journal and the local ledger. A stable criterion of the same check blocks or waits as before. From this step on every trial, a question's too, has its own lock and its own budgets.

What it builds on:

| Today | What it does | What changes |
|---|---|---|
| `for_setting` in `src/cli/check_evaluator.rs` | keeps the criteria whose policy is `Act` and drops a check left with none | also returns, by state, the checks with only the criteria whose policy is `Record`; the view the engine gets stays as it is |
| `CliCheckEvaluator`, same file | runs the command, grades, and returns the records and fallbacks in the gate's result | gains a way to grade a set-aside check that returns only records, and keeps a mixed check's output for it; what a stable criterion does stays as it is |
| `TickGates::evaluate` in `src/cli/mod.rs` | substitutes all gates, then runs them | its substitution can be used for one set-aside check; what it does for the gates stays as it is |
| `DeciderPort` in `src/engine/decider.rs`, and `CliDeciderPort` | asks questions; a trial question takes `decider.lock` and a call of the shared budget | gains `trial_checks(&mut self, state: &str)`, which does nothing by default; a trial question takes the trial lock and a call of the trials' budget |
| the engine's loop in `src/engine/advance.rs` | decides what blocks inside `if !template_state.gates.is_empty()` | calls `trial_checks` once for each state it reaches, before that decision, and also when the state has no gates left |
| `TrialHolder` in `src/cli/trial.rs` | keeps one trial, and a second one replaces it; writes ledger lines for questions | keeps several, in order; knows the trial lock and both budgets; also writes a line for a written `decider_checked` |
| `handle_next` in `src/cli/mod.rs` | creates the holder after `append_closure`, which writes the loop's events with `append_event` | creates it before; the closure's ordinary append goes through the holder |

How it works:

1. **Order in a state.** The gates run first, with the stable criteria. Then `trial_checks` grades what was set aside, then the engine decides what blocks. A gate whose `{{KEY}}` is refused still ends the tick before `trial_checks`. `koto next --to` grades no trial.
2. **The command.** A mixed check runs its command once: the stable criteria are graded in the gate, and the trial uses the output kept for that state, which is forgotten after `trial_checks`. A check with only trial criteria runs its command through `run_shell_command_within`, with the check's own `timeout` as the limit until step 10 makes it shorter; 0 or unset means 30 seconds, as in `run_shell_command`, whose constant becomes visible to the crate for this. That run isn't passed to `CommandEnv::record`, which feeds the hint about failed commands. No other thread of `koto next` may start a process meanwhile; the step checks that by reading and says so in its report.
3. **Substitution.** The set-aside checks are never part of the gates the engine substitutes. Each is substituted by itself, after its declaration hashes were taken, so one that can't be resolved, or whose value is refused, becomes `extraction_failed` and touches no other check. Hashes and criteria come from the same selection, since they are matched by position.
4. **What is left out.** The port reads the log for the visit. A check with an override that counts on this visit is skipped; one on a check marked `overridable: false` doesn't count, as in the engine. When the log can't be read, or no longer has the session in this state, nothing is asked or recorded and the run goes on. The fallback `grade` builds for a criterion without a verdict is dropped, so the agent is never asked.
5. **Asked once.** A criterion with a verdict, or with an attempt that got none, isn't asked again for the same declaration, unit and input on the visit. An outcome that sent nothing (`over_budget`, `extraction_failed`, `not_graded`, `busy`, `cap_spent`, `unit_limit`) doesn't stop a later tick from asking, but it's recorded once on a visit for each criterion, unit, input and reason. Otherwise a state that waits for ten ticks would record it ten times. A stable criterion keeps today's rule.
6. **The lock.** A trial takes `classifier-trial.lock` in the session's folder and never `decider.lock`, and tries it once until step 10. The holder keeps a weak reference to it. A later trial of the same command gets the same hold; each kept record set and the question's `VisitGuard` own a share, so the lock is free once the records are handed over, or at once when a trial left none. If another command has it, a criterion is recorded as `busy` and a question isn't asked. A trial never waits for a lock, so holding both can't block two commands on each other.
7. **The budgets.** Trials have four calls and 32 units per command, each the size of today's. Questions and checks on trial share the four calls. The engine's own limit of four consulted stops in one command stays as it is, so after four stable questions that were applied a trial question isn't asked; a trial question ends the command's loop and so takes no stop from a stable one. A state with four trial criteria therefore leaves none for an experimental question in it; step 11 records that as `cap_spent`.
8. **Where the records go.** They are handed over with the first event after them that goes through the holder: those the loop appends, `scheduler_ran`, and those `koto next` appends itself after the loop. In a state with no wait in effect that is the first event of a stable question in the same state, `transitioned` when the run moves on, or the first `rule_delivered` or `instructions_delivered` when it stops; with a wait in effect `wait_ended` can come first. They never go with the same state's `gate_evaluated`, which is written before. What a helper writes takes none along: `context_cleared`, which follows a transition that already did, `batch_finalized`, and a wait that `koto next` records or settles. Each record keeps the visit and time of its grading.
9. **The ledger.** `finish` writes a stable criterion's line at once, as today. A trial's line is written after its event, and only when that was written.
10. The comment on `lock_wait_for`, which counts only what a stable use can hold the lock for, becomes true again. The comments that say a trial keeps `decider.lock` are corrected: in `src/cli/trial.rs`, `src/cli/decider_port.rs`, `src/engine/decider.rs` and `src/session/mod.rs`. The lock order written down in `src/engine/persistence/append.rs` names the trial lock beside `decider.lock`.

If a stable use can't be kept free of a trial this way, the step stops and the plan's owner is told before anything else is built.

**Acceptance Criteria**:

- [ ] On `experimental` an experimental and an unnamed criterion are each asked once and leave a `decider_checked` with `mode: shadow` and `blocked: false`, the experimental one with its level. On `stable`, with a key alone, with `KOTO_DECIDER=auto` and on `none` neither is asked, and a check with no stable criterion doesn't run its command. (R1, R4, R11)
  `a_trial_criterion_is_asked_only_on_experimental`
- [ ] States and responses, `attempts` included, are the same on `stable` and `experimental` for a pass, a fail, an answer below the threshold, a timeout and an error of the provider, for a check of its own and one beside a stable criterion. The unnamed criterion says `mode: veto`, so only the level keeps it from blocking. In the timeout case every reply is held, so the stable criterion times out in both runs, however fast the machine is. The trial adds no `gate_evaluated`, `decider_fallback` or `rule_delivered`. (R4, R9, R18)
  `a_trial_check_gives_the_same_states_and_responses_as_stable`
- [ ] For each reason a criterion can go without a verdict, an experimental one leaves the reason and the state goes on, while a stable one waits for the agent. (R19)
  `each_reason_is_recorded_and_holds_nothing_on_trial`
- [ ] In a mixed check the stable criterion blocks on its fail, the experimental one's fail is recorded, and the command runs once. (R9)
  `a_mixed_check_blocks_on_its_stable_criterion_alone`
- [ ] In a state that has no wait and records none: when the run moves on, the record stands directly before `transitioned` and names the visit that ends. When it stops, it stands directly before the first event `koto next` appends itself. A trial beside another gate that fails is recorded too. (R22)
  `a_checks_record_goes_in_before_the_next_event`
- [ ] A verdict, and an attempt that got none, isn't asked again for the same input on the visit; a changed input is. Three ticks on an unchanged input that sends nothing leave one record for it.
  `a_trial_criterion_is_asked_and_recorded_once_for_an_input`
- [ ] A trial-only check whose `{{KEY}}` can't be resolved is recorded as `extraction_failed`. The stable check beside it is still graded and the response is the one from `stable`. A second case has a trial-only check whose command doesn't exist: it's `extraction_failed` too, and the response and standard error are those from `stable`, in a session where a gate with the same command does bring the note about the command's environment. (R18)
  `a_trial_check_that_cannot_run_changes_nothing_for_a_stable_one`
- [ ] `koto decider answer` for an experimental criterion is refused with `no_fallback`.
  `a_trial_criterion_takes_no_answer_from_the_agent`
- [ ] The exported record names the level, the verdict or the reason, and the visit, for an experimental and an unnamed criterion. No agent's answer is recorded for either. (R24, R25)
  `the_exported_check_names_the_level_and_the_visit`
- [ ] Only a written `decider_checked` gets a ledger line, after its event. Without the test variable there is no event and no line, and the response is the same. When the tick ends in an error after the trial, the error is the one from `stable` and the ledger holds no line.
  `only_a_written_check_reaches_the_ledger`, `a_lost_check_is_never_counted`
- [ ] A stable question in the same state as a trial check is asked and applied as on `stable`, although the trial's records are still held when it's asked. (R2)
  `a_stable_question_beside_a_trial_check_is_still_asked`
- [ ] A trial and a stable use never share a lock. First case: the test holds `classifier-trial.lock`, as another command's trial would, and `koto next` still asks and applies a stable check, while its trial criterion is `busy` and its trial question isn't asked. Second case: the provider's limit is set to its longest, 10 seconds, and every reply is held; once the trial's request has arrived, the test finds `decider.lock` free and `classifier-trial.lock` taken, and lets the reply go.
  `a_trial_holding_its_lock_leaves_another_commands_stable_check_answered`
- [ ] Trials take no calls from stable uses: four experimental criteria beside a stable question, the same four with a stable criterion in the next state, and a trial check that uses all 32 units before a stable unit check in the next state. The stable use is asked in each.
  `trial_checks_leave_stable_uses_their_calls`
- [ ] A state with an experimental check and an experimental question leaves both records, the check's first, each once, under one hold of the trial lock.
  `two_trials_in_one_command_are_both_recorded_in_order`
- [ ] A trial question that timed out leaves exactly one `decider_consulted` with `koto.decider.outcome` `error` and `koto.decider.error_class` `timeout`, for both levels, and the agent's record says `no_answer`. Every reply is held, so none can arrive, and the test doesn't read the stand-in's count. The case leaves `the_agents_record_holds_the_trials_answer`, whose other cases keep the count.
  `a_trial_that_timed_out_is_recorded_as_asked`
- [ ] A request with two questions leaves exactly one `decider_consulted` beside two `decider_field` records, each with the level. The case leaves the same test. (R24)
  `two_questions_in_one_trial_leave_one_consulted_record`
- [ ] No test this step adds, brings back or changes fails because a machine is slow. The longest time a test allows is only there to end a hung run. Each of these tests that needs a provider's answer sets the provider's limit to 10 seconds, the longest koto takes, and each that needs a timeout has every reply held.

**The nine waiting tests**: each loses its `#[ignore]`, and the step's report names each with its result. One that still can't run goes to the plan's owner before the step is finished.

| Test | What brings it back |
|---|---|
| `the_shipped_shadow_fixtures_never_block` in `tests/decider_check_fixtures.rs` | criteria on trial are graded again; no assertion changes |
| `an_escape_never_blocks_on_trial` in `tests/decider_check_run.rs` | the same; no assertion changes |
| `over_budget_and_empty_extractions_send_nothing_on_trial`, same file | the same, and its first half is rewritten, since a trial no longer waits for the agent: `done`, a record `unanswered` with `over_budget` and 2,561 bytes, no fallback, no request |
| `shadow_never_blocks_on_a_verdict_and_logs_the_check_as_passed`, same file | the same, and it asserts that there is no `gate_evaluated` instead of reading one; state, mode and `blocked` stay. Renamed `a_verdict_on_trial_never_blocks_and_writes_no_gate_event` |
| `the_agents_evidence_cannot_route_past_a_waiting_check_on_trial`, same file | the same, and it's reversed, since the check doesn't wait: the evidence takes the run to `work`, nothing is pending, one request was sent. Renamed `the_agents_evidence_routes_past_a_check_on_trial` |
| `a_fail_answer_on_trial_is_recorded_and_does_not_block`, same file | the same, and it's replaced by `a_trial_criterion_takes_no_answer_from_the_agent`: it uses the file's `looping_template`, so the run stays in `review`, where the criterion is declared: nothing is pending, there's no fallback, and the answer is refused with `no_fallback` |
| `overriding_a_check_on_trial_writes_no_override_record`, same file | the same, and it gains one assertion: with the slice changed, the next tick on the visit asks nothing more. With the same slice it couldn't fail |
| `a_failing_shadow_criterion_delivers_nothing` in `tests/decider_rules.rs` | the same; no assertion changes |
| `a_criterion_on_trial_writes_its_fail_as_not_blocking` in `tests/run_journal_checks_test.rs` | the same, and the test sets `KOTO_TEST_HELD_RECORDS=append`, because this file builds its own command |

**Other existing tests that change**: these say today that no criterion is asked on `experimental`. What they say about the other settings stays as strict as it is.

- `tests/classifier_stability.rs`: `experimental_and_an_old_auto_give_the_same_run_as_stable` and its helper `walk`, whose last command also asks `tone` on `experimental`, after `reasons`, while the responses stay equal to those on `stable`; the criterion half of `a_use_without_a_level_is_experimental_and_never_acts` and its helper `assert_check_left_out`; `a_check_that_mixes_named_and_unnamed_criteria_asks_only_the_stable_one`, which asks both on `experimental` and is renamed `a_mixed_check_asks_the_unnamed_criterion_only_on_experimental`; `the_agents_record_holds_the_trials_answer`, as above
- `tests/classifier_setting.rs`: the criterion half of `a_use_without_a_level_acts_on_no_setting`
- `src/cli/trial.rs`: `only_a_written_record_reaches_the_ledger` and `a_held_record_keeps_its_time`, only where the holder's form changes

**Check**: Five are seen to fail first, and the report quotes each: `a_mixed_check_blocks_on_its_stable_criterion_alone` and `a_checks_record_goes_in_before_the_next_event` on the code before this step; `a_trial_check_gives_the_same_states_and_responses_as_stable` against a version that keeps the trial criteria in the gate; the second case of `a_trial_holding_its_lock_leaves_another_commands_stable_check_answered` against one that takes `decider.lock` for a trial; and `a_trial_that_timed_out_is_recorded_as_asked` with the request left out. Then these pass, each through `scripts/without-session-env.sh` with a throwaway home:

- `cargo test --lib` for `check_evaluator`, `trial`, `decider` and `engine::advance`
- `cargo test --test <name>` for `classifier_stability`, `classifier_setting`, `decider_check_run`, `decider_check_fixtures`, `decider_rules`, `run_journal_checks_test`, `decider_consult`, `decider_report`, `decider_ledger`, `decider_units_fallback`, `decider_units_next`, `command_within_limit` and `doc_names`
- `scripts/check-test-crate-rules.sh`, `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings`

The three koto skills are read against the diff. The guides change only where this step makes them untrue or where a trial's command has a limit users have to know; the rest waits for step 13:

- `docs/guides/cli-usage.md`, the paragraph on `classifier.stability`: it says a criterion that is experimental or names no level isn't asked on any setting yet. Until the append step no store keeps its verdict either, and the paragraph says so.
- `docs/guides/decider-authoring.md`, beside the text on a check's `command`: that on `experimental` the command of a check with no stable criterion only reads, and these limits, in these words:
  - "On macOS koto ends only the command's own process group, so a process that has left the group can go on running after the limit."
  - "On Linux, a command whose processes leave its group and keep starting new ones faster than koto can look may leave some of them behind; the result says so, unless koto had other processes below it before the command started. Those can be left over from an earlier command in the same koto process that koto couldn't fully end."
  - "On Linux, exited processes that an experimental check's extraction command leaves without a parent keep their place in the process table until the command is over, and a few until `koto next` ends. If a process limit is reached during that time, the command, and anything else under the same limit, can't start new processes until koto has cleared them." Step 10 adds "about two seconds at most" to the first of these, once that limit exists.

**Size**: about 350 lines of code and 850 of tests, without blank lines and comments; for code, added lines count. Work stops at 400 lines of code or 1,050 of tests, or when a source file that isn't listed is needed, and the plan's owner is told. The lock, the budgets and the holder go in first, in a commit of their own that changes no response; the criteria follow.

**Dependencies**: Step 8

**Files**: `src/cli/check_evaluator.rs`, `src/cli/decider_port.rs`, `src/cli/trial.rs`, `src/cli/mod.rs`, `src/engine/advance.rs`, `src/engine/decider.rs`, `src/action.rs` (one constant's visibility), `src/session/mod.rs` and `src/engine/persistence/append.rs` (a comment each), `docs/guides/cli-usage.md`, `docs/guides/decider-authoring.md`, `tests/support/decider_session.rs`, `tests/classifier_stability.rs`, `tests/classifier_setting.rs`, `tests/decider_check_run.rs`, `tests/decider_check_fixtures.rs`, `tests/decider_rules.rs`, `tests/run_journal_checks_test.rs`

### Step 10: trials wait at most two seconds in a command and take nothing from a stable use

**Goal**: On `experimental`, everything one `koto next` does for its trials shares 2,000 ms: waiting for the trial lock, running an extraction command and ending it, the calls and a retry. Ending a command normally fits in as well; a loaded machine can take longer for it. When they're used up the run goes on, with the states and responses it has on `stable`. A stable use keeps its own waits, retries and calls. A command that ends in an error after a trial says once that the trial's record is lost.

What it builds on:

| Today | What it does | What changes |
|---|---|---|
| `TrialHolder` in `src/cli/trial.rs` | keeps the records, the trial lock and the trials' two budgets; tries the lock once | also keeps the time account; waits for the lock within it |
| `extract_on_trial` in `src/cli/check_evaluator.rs` | runs the command with the check's own `timeout` | with the shorter of that and what the account allows |
| `consult`, same file, and `CliDeciderPort::consult` | one call with the provider's full `timeout_ms`; a check retries once, with a full timeout again | a trial's call gets the shorter of `timeout_ms` and the time left, and is retried only when time is left |
| `Decider` in `koto-session-reader/src/decider/types.rs` | `decide(request)` | gains `decide_within(request, limit)`, which by default calls `decide`; `JevDecider` uses the shorter limit |
| `ContextStore` in `src/session/context.rs` | `get`, which on a cloud-backed store may fetch the key | gains `get_local`, which by default is `get`; the cloud store reads this machine's copy |
| `DeciderPort::trial_checks(state)` in `src/engine/decider.rs` | grades a state's checks on trial | is also told whether the state has a question on trial |
| `koto::exit::register` | runs hooks when a command ends | prints the warning when records are still held |

How it works:

1. **The account.** `TrialAccount` lives in the holder, so the port and the evaluator share it. It starts with 2,000 ms. A piece of trial work opens a span and closing it takes the time that passed off the account; the time left is always read with the open span counted. `grade_trials` is one span and a trial question's `consult` is another. What happens between them, a stable use or a gate, costs the trials nothing. Handing the records over isn't in a span.
2. **What each wait gets.** No command, call or retry is started with less than 50 ms left. The lock is always tried once, since one try doesn't wait.
   - The trial lock: tried once whatever time is left, then again every 50 ms until the time is up. A command that already holds it doesn't wait.
   - An extraction command: the shorter of its `timeout` and the time left less 200 ms. The 200 ms are for ending it. They're an aim, not a bound: normally a command that has to be ended stays within the 2,000 ms, and on a loaded machine ending it can take longer. So a command gets at most 1,800 ms, and 1,300 ms in a state with a question on trial. A command isn't started when that leaves it under 50 ms.
   - A call: the shorter of `timeout_ms` and the time left. A call that isn't started takes no slot from the budget.
   - A retry: as today's, once and for the same errors, and only with 50 ms left.
3. **500 ms for the state's question.** In a state that has a question on trial, the time left for its checks is 500 ms less. The engine says so when it calls `trial_checks`, by the policy it asks questions by. They're also kept when the question then isn't asked, because it was asked before on the visit, a gate failed or the calls are used up. That costs a check at most those 500 ms.
4. **No other waits.** During trial work the queued run records aren't sent: not while waiting for the lock, before a call or before a retry. A trial question's context inputs are read with `get_local`. A key that isn't on this machine makes the input unavailable, and the record says so as it does today. `Backend` and `RecordingStore` each have a `get_local` of their own, since the default would fetch: `Backend` calls its store's, and `RecordingStore` also records the read, as `get` does. The cloud store's reads its local store and sends no request, not for a migrated session either.
5. **What is recorded until step 11.** A call that ran out of time is recorded as asked, with `timeout`. A criterion that didn't get the lock is `busy`, and one whose command was ended is `extraction_failed`, as in step 9. A criterion whose command wasn't started, or that got the lock with no time left for its call, leaves no record, and neither does a question that wasn't asked; a later tick may ask them. A command that wasn't started has to be told apart from one that couldn't be resolved, because `grade_output` takes a missing output for `extraction_failed` today. Step 11 gives these cases their own reason.
6. **The warning.** The holder registers one exit hook when it first holds something. The hook reads a flag that is set while records are held and cleared when they're handed over. If it's still set, it prints one line: `warning: koto next ended before it could record what the classifier was asked on trial; the next one may ask again`. The flag is shared through an `Arc`, since a hook must be `Send` and the holder isn't. A killed command prints nothing.
7. **SIGTERM and SIGINT.** koto notices them between two pieces of work, as on `stable`. A trial makes it react later by at most the time its trials have left. The step checks this by reading and changes nothing.
8. **A limit for tests.** `KOTO_TEST_TRIAL_LIMIT_MS` replaces the 2,000 ms, only in a debug build. The function that reads it is compiled under `#[cfg(debug_assertions)]`, and its counterpart under `#[cfg(not(debug_assertions))]` returns the 2,000 ms and names no variable, so a release build has no code that could read it. The report quotes both. Unlike `KOTO_TEST_HELD_RECORDS`, the variable stays after the append step, because the tests go on needing it. It's read once, where `handle_next` makes the holder; unit tests give the holder its limit directly. `Harness::koto()` sets 60,000, so that no test that needs a trial's answer depends on how fast the machine is. A test file that builds its own command sets it itself.

**Acceptance Criteria**:

In the first five, the variable isn't set, so the real 2,000 ms hold, and `timeout_ms` is 10,000, so only the account can end a call. A try runs the same template on `stable` and on `experimental` and takes the difference in time. A machine can be slow for a moment, so each of the five has two kinds of condition:

- *On every try*: the visited states and the responses are those from `stable`, no lock file is held afterwards, and nothing of an extraction command is left; the test waits for that with its guard against a hung run, since a killed process can take a moment to exit. In the first three the run on `experimental` itself takes at least 1,500 ms, so the trial did wait. That is no difference between two runs, because a slow run on `stable` would make a difference smaller. One miss fails the test.
- *On at least one try of five*: the difference is at most 2,500 ms, and what only a machine that is fast enough reaches, which the criterion names. One try has to meet all of these together. The test stops at the first that does, and fails when all five miss, with the measured times in its message.

- [ ] A provider that never replies, to one command that reaches an experimental criterion and, in the next state, an experimental question, adds at most 2,500 ms, with the states and responses from `stable`. (R18, R20)
  `a_provider_that_never_replies_adds_at_most_2500_ms`
- [ ] The same when the test holds `classifier-trial.lock` all the time; nothing is asked. (R20)
  `a_held_trial_lock_adds_at_most_2500_ms`
- [ ] The same when the extraction command sleeps for a minute. Afterwards both lock files are free. On Linux no process of the command is left, one that left the process group included; on macOS none of its group is. In a second case a server and its child, started below koto before the trial, still run; the test ends them. (R20)
  `a_slow_extraction_adds_at_most_2500_ms_and_leaves_no_process`
- [ ] The same when the extraction takes 800 ms, the lock is freed 800 ms after the extraction ended, and the provider never replies, in a state without a question. The command writes a marker file as its last act, and the test counts the second 800 ms from when it sees that file. On at least one try: the request was sent, so all three waits took place. The lock is free after about 1,600 ms, which leaves the call about 350 ms; on a slow machine nothing is left for it. (R20)
  `three_waits_in_one_command_share_one_limit`
- [ ] An answer after 1,500 ms to the only experimental use is recorded. On at least one try: the record holds the answer. Any other try has the `timeout` or, with no time left, no record. This test compares no times. (R20)
  `an_answer_after_1500_ms_is_recorded`

In the rest the limit is 60,000 ms unless one is named, and no time is compared with anything but the test's own guard against a hung run.

- [ ] A trial waits for the trial lock: the test frees it 800 ms after koto started, and the criterion is asked and recorded.
  `a_trial_waits_for_the_trial_lock`
- [ ] In a state with a question on trial, its checks see 500 ms less than the account holds, and the question sees all that is left. A unit test of the account shows it with the clock passed in: after checks that used all they were given, 500 ms are left for the question, and without the reserve none. A unit test in `src/engine/decider.rs` or `src/engine/advance.rs` shows that `trial_checks` is told of a question on trial, and isn't told of one for a stable question, a question the setting leaves out, or a state without one.
  `a_states_checks_leave_500_ms_for_its_question`
- [ ] A held trial lock costs nothing on `stable`: with a limit of 600,000 ms and the lock held by the test, `koto next` on `stable` ends, and it leaves the lock file alone. (R22)
  `a_held_trial_lock_costs_nothing_on_stable`
- [ ] On both settings a stable check whose first call fails is retried, and one that finds `decider.lock` taken waits until the test frees it. A trial in the state before has used up its time, with a limit of 300 ms. The trial uses up its time waiting for `classifier-trial.lock`, which the test holds, so it sends no request and takes no reply meant for the stable use. (R20, R22)
  `a_stable_check_retries_and_waits_on_both_settings`
- [ ] A stable question is asked and applied after trials that used up the whole limit of 300 ms, while the trial lock is still held, as another command's trial would hold it. The trial uses up its time waiting for `classifier-trial.lock`, which the test holds, so it sends no request and takes no reply meant for the stable use. (R22)
  `a_stable_question_is_asked_after_trials_used_up_their_time`
- [ ] In a check with a stable and an experimental criterion whose command takes three seconds, the command isn't cut short with a limit of 300 ms: it ran once, the stable criterion is graded on all it printed, and the experimental one isn't recorded as `extraction_failed`. With a limit of 60,000 ms the experimental one is graded on the same output. The state has no question. (R20)
  `a_slow_command_of_a_stable_criterion_is_not_cut_short`
- [ ] In a cloud-backed session against the stand-in bucket, a trial question's context key that only the bucket has isn't fetched: no request names it, the record says the input is unavailable, and the state and response are those from `stable`. That run has the records written by `KOTO_TEST_HELD_RECORDS`. In a second one, with the records dropped, the bucket gets the same requests on both settings; the second plan shows it with the records written.
  `a_trial_reads_context_from_this_machine_only`
- [ ] A tick that ends in an error after a trial gives the error and exit code from `stable` and one more line on standard error, the warning. The log and the ledger hold nothing of the trial, and the next tick asks again. A tick that succeeds prints no warning, also when the records were dropped. (R18, R21)
  `a_lost_trial_gives_one_warning`, and the two tests from steps 8 and 9 that compare standard error with `stable`
- [ ] An override that `koto overrides record` refuses, because the check says `overridable: false`, doesn't switch its trial off: with a changed slice the next tick asks again. A unit test puts such an override into the log directly, which the command never does, and gets the same.
  `a_refused_override_leaves_the_check_on_trial`
- [ ] When another command moves the session on while a trial's extraction command runs, nothing is asked and no `decider_checked` is recorded. The command is held open with a file, not with a sleep.
  `a_trial_of_a_state_the_session_left_asks_nothing`
- [ ] A check's own `timeout` of one second ends its command on trial, and the criterion is `extraction_failed`.
  `a_trial_commands_own_timeout_still_ends_it`
- [ ] `koto next --to` runs no command of a check on trial and asks nothing.
  `koto_next_to_grades_no_trial`
- [ ] Unit tests of the account: time outside a span isn't counted, two spans add up, the time left never goes below zero, and it falls within an open span. The clock is passed in, so none of them sleeps.
- [ ] A call with a shorter limit than `timeout_ms` ends by that limit, and one with a longer limit by `timeout_ms`, against a reply that never comes. The other of the two limits is longer than the test's guard against a hung run, and no time is compared. It's a unit test in `src/decider/jev.rs`, because the settings allow at most 10,000 ms. Its server is a local listener that never answers.
  `a_call_ends_by_the_shorter_of_its_two_limits`
- [ ] No test this step adds or changes fails because a machine is slow, apart from the five above, which would need five slow tries in a row. If one of those five doesn't hold here with other work running, the measured times go to the plan's owner before the test or the requirement changes.

**Existing tests that change**:

- `tests/classifier_stability.rs`: `a_lost_trial_is_never_counted` and `a_lost_check_is_never_counted` expect the warning when the tick ends in an error, and no other difference; the first case of `a_trial_holding_its_lock_leaves_another_commands_stable_check_answered` sets a limit of 300 ms, because its trial now waits for the lock; the check has a stable criterion too, so its command isn't on the trial's time and the lock is tried
- the same file: the `busy` case of `each_reason_is_recorded_and_holds_nothing_on_trial` and the ticks of `a_trial_criterion_is_asked_and_recorded_once_for_an_input` that run while the test holds the lock set a limit of 5,000 ms. The command runs first, on the trial's time, and at 300 ms it would get 100 ms, which a slow machine can miss
- `tests/run_journal_checks_test.rs`: `a_criterion_on_trial_writes_its_fail_as_not_blocking` sets the limit
- unit tests that make a `TrialHolder` give it a limit; a holder that is expected not to get a taken lock gets a limit of 0, so it tries once: in `src/cli/trial.rs` `several_trials_go_out_in_order_under_one_lock` and `a_trial_that_left_nothing_lets_the_lock_go`, in `src/cli/decider_port.rs` `a_question_on_trial_shares_no_lock_and_no_call_with_a_stable_one`

**Check**: Five are seen to fail first, and the report quotes each: `a_provider_that_never_replies_adds_at_most_2500_ms` and `a_trial_waits_for_the_trial_lock` on the code before this step; `a_states_checks_leave_500_ms_for_its_question` without the 500 ms; `a_trial_reads_context_from_this_machine_only` with `get` in place of `get_local`; `a_lost_trial_gives_one_warning` without the hook. The report gives the measured differences of the first four criteria, without load and with the step's own test run beside it. It also says, by reading, which other wait a trial could still meet. Then these pass, each through `scripts/without-session-env.sh` with a throwaway home:

- `cargo test --lib` for `check_evaluator`, `decider_port`, `trial`, `decider`, `exit` and `engine::advance`
- `cargo test --test <name>` for `classifier_stability`, `classifier_setting`, `decider_check_run`, `decider_check_fixtures`, `decider_rules`, `run_journal_checks_test`, `decider_consult`, `decider_report`, `decider_ledger`, `decider_client`, `decider_units_fallback`, `decider_units_next`, `command_within_limit`, `cloud_context_read_test` and `doc_names`
- `cargo test` in `koto-session-reader`
- `scripts/check-test-crate-rules.sh`, `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings`

The three koto skills are read against the diff. `docs/guides/cli-usage.md` gets one sentence on what `experimental` costs, about two seconds at most in one `koto next`. `docs/guides/decider-authoring.md` gets "about two seconds at most" in its sentence on the process table, after "until the command is over", and one sentence on an extraction command that is ended when the time is up. The rest waits for step 13.

**Size**: about 230 lines of code and 750 of tests, counted as in step 9. Work stops at 300 lines of code or 950 of tests, or when a source file that isn't listed is needed, and the plan's owner is told. The account, the shorter limits and `get_local` go in first; the warning follows in a commit of its own.

**Dependencies**: Step 9

**Files**: `src/cli/trial.rs`, `src/cli/check_evaluator.rs`, `src/cli/decider_port.rs`, `src/cli/mod.rs`, `src/decider/jev.rs`, `koto-session-reader/src/decider/types.rs`, `src/engine/decider.rs`, `src/engine/advance.rs`, `src/session/context.rs`, `src/session/context_log.rs`, `src/session/cloud.rs`, `src/session/mod.rs`, `docs/guides/cli-usage.md`, `docs/guides/decider-authoring.md`, `tests/support/decider_session.rs`, `tests/classifier_stability.rs`, `tests/cloud_context_read_test.rs`, `tests/run_journal_checks_test.rs`

### Step 11: a trial that ran out of time or calls leaves a record that says so

A question or criterion that wasn't asked in time is recorded as `not_asked` with `not_asked_in_time` or `cap_spent`, apart from one that was asked and timed out; the question isn't asked again on the visit, a criterion may be, and a real consultation on the visit wins over a `not_asked` one in the agent's record; a key the provider rejects gives one warning in a `koto next`, not one for each trial request; and the comment on `MAX_CONSULTATIONS_PER_CALL` in `src/engine/decider.rs` says what the code does, that the engine's own count takes stable and trial questions together (R21, R23).

### Step 12: the report compares trials with the agent and leaves unasked ones out

`koto decider report` counts stable, experimental and unnamed records as today, shows the `not_asked` ones in a column of their own outside its comparison, and speaks of making a use stable as a maintainer's decision; its fixture run works on `stable` and `experimental`, needs a key, and is refused on `none` with the new setting's name; the answer to an experimental or unnamed question with no agent's decision beside it, for example after `koto next --to`, counts neither as agreement nor as disagreement and stands in a group of its own, "no decision recorded", which `trial_without_an_agents_decision_has_a_group_of_its_own` shows; an agent's decision with no classifier's record beside it, as after a lost trial, counts in no group at all, neither as agreement or disagreement nor as not asked, which `a_lost_trial_is_in_no_group` shows; a trial that got no answer stays in today's counts of errors and missing inputs and isn't listed as a disagreement, and criteria keep their own table; a value left behind with `--to` still isn't proposed as stable, which is a condition of its own and adds nothing to the disagreement count; and the passage of `docs/guides/decider-authoring.md` that calls such an exit the evidence that matters most is changed to agree with this (R26, R27).

### Step 13: someone who follows the guide or the koto skills sets a level and a setting correctly

User documentation: the guides, reference pages, `docs/workspace-layout.md`, the koto-author, koto-user and koto-adhoc skills and the changelog entry, whose opening is given in the Implementation Sequence, describe levels and the setting and cover the four points of R32, the guide advises in one sentence against extraction commands that call koto and says next to the advice to raise the minimum version that a stable check passes without asking on an older koto that continues a newer session, and that a check koto leaves out under `none` or without a key, or that an older koto doesn't ask in a newer session, proves nothing, so one that must hold can't rely on the classifier alone, the guide also says that a trial check's verdict is compared with what happened next in the run, not with a decision of the agent, and that this is weaker evidence (R25), where it explains how to read the exported records it says that an agent's decision without a classifier's answer can mean that koto never asked or that a trial's record was lost, and that the two can't be told apart, the guide and the release note say that koto ships with no use marked stable, so nothing is asked on the default setting until a template marks one, while `experimental` does ask, no page still says that a mode decides whether an answer acts, the sentence "still waits for your answer" in the koto-user skill and the table of `veto` and `shadow` in `docs/guides/decider-authoring.md`, with the paragraph after it, say what step 9 made true, and the rewritten evals and one new one pass with their results in the pull request (R30 to R32).

### Step 14: the sample workflow does what each setting promises

The PRD's sample workflow, run in a throwaway home with a key once with nothing set and once for every row of the settings table (`stable`, `experimental` and `none`), gives the requests, routes and records its acceptance criteria list, and step 5's run is repeated with a session that holds a trial's records, a `not_asked` one among them; it starts only when the append path of the second plan is on the branch, and while it isn't, this step ends waiting on an open question, as the Implementation Sequence says; `main` is merged once more before the pull request, the output is shown there, and every criterion of the PRD is ticked with the test or run that shows it, the 28 rows of old settings by their tests from step 2 (R2, R5, R10, R11, R15, R28, R29).

## Implementation Sequence

Steps 1 to 13 run in order and need nothing that isn't on `main` today. Steps 5, 6
and 7 don't need each other, and step 7 needs nothing from an earlier step; it's built after step 6 because the steps run one at a time. Step 14 waits for the
second plan.

Step 3 and the later ones are one line each. The plan's owner details each when
the step before it is done, from what that step showed, and takes its criteria
from the PRD's list and from the deliverables of the design's phases. Three things
can change a later step. If an older koto in step 5 behaves otherwise than the
design says from reading its code, the compiled form of step 1 has to change. If
the limit in step 10 can't be held, the design is changed first. And a tick that
succeeds without a further event after a trial would break the way steps 8 and 9
write their records.

**What the steps use while the append path is missing.** Step 8 adds
`append_event_with(held, event)` to the session trait and passes it on in the
`Backend` enum, so that a store's own version is reached. Each held record comes
with the visit it was made on and its own time. The method returns the event's own
result and says for each held record whether it was written, dropped or failed. A
held record is handed over once, whatever the result. Until the second plan is
built, the method appends the event as today and answers "dropped" for every held
record. So no trial is recorded, and a question may be asked again on the same
visit.

To test what the records hold, a debug build that finds
`KOTO_TEST_HELD_RECORDS=append` in its environment appends each held record with
today's `append_event` and then the event, and goes on to the event when a record
fails. A release build never reads the variable, like the other `KOTO_TEST_`
names. Every test of steps 8 to 12 that runs on `experimental` sets it, also one
that expects no record or an unchanged response. The only exceptions are the tests
that show the dropping itself. The tests run the real binary, so the records reach
the log, the run journal, the local ledger and the report as they will later. Step
8's report shows one run of a release build with the variable set, which keeps no
record. Step 8 also has a test with a store that answers "dropped" and "failed",
which shows that a line goes into the local ledger only for a record that was
written. The second plan replaces the method's body in the local and the cloud
store, takes the variable out, and changes no caller. The same tests then have to
pass without it. Step 10's `KOTO_TEST_TRIAL_LIMIT_MS` stays.

**Which log events count as a session's step.** Since koto#1319 a log line that
says a session was started, moved or carried on also names the koto home it was
written in, as `home_id` and `home_machine` beside `payload`. `is_step` in
`src/engine/step_home.rs` lists those event types, and every other type is no
step. This change adds no event type, so far or later. It changes or writes these:

| Event | What this change does with it | A step? | Why |
|---|---|---|---|
| `decider_consulted` | names the level for each question; later also written for a trial | no | It records what the classifier was asked and said. The session stays where it is. |
| `decider_checked` | names the level (step 6); later also written for a trial | no | It records a verdict on a criterion. Whether the run waits or moves is in the events that follow. |
| `decider_fallback` | names the level (step 6) | no | It hands a criterion to the agent, and the state doesn't change. |
| `decider_check_answered` | nothing; only its exported record gains the level | no | It's the agent's answer to a criterion. The move it allows is a `transitioned` event. |
| `context_read` | nothing; later also written for what a trial read | no | It records that a key was read. |
| `gate_evaluated` | its form is as before; it lists only the criteria that may act, and a check with none left gets no such event | yes, as before | It's the result of a gate the run is routed on. A trial is graded outside the gates and writes none. |
| `rule_delivered` | its form is as before; only a criterion that may act can deliver its rule, so an unnamed one no longer does and a stable one does | no | It records that a rule's text was handed to the agent. |
| `evidence_submitted` with the source `decider` | written for a stable answer that acts, and never for a trial | yes, as before | It's evidence, and the run is routed on it, whoever gave it. |

So `is_step` stays as it is, and a trial never writes a step. The second plan
judges any event it adds in the same way. A test that compares the logs of two
koto homes leaves out `home_id` and `home_machine` and nothing else.

**What step 9 has to bring.** Its detailed entry takes each of these over as a
criterion with its test.

- **A lock of its own.** From this step on every trial, a question's too, takes `classifier-trial.lock` and never `decider.lock`. A stable question beside an experimental check is still asked and applied, which `a_stable_question_beside_a_trial_check_is_still_asked` shows. Another command's stable use never waits for a trial's lock or goes unanswered because of it, which `a_trial_holding_its_lock_leaves_another_commands_stable_check_answered` shows with a trial that holds its lock while another command makes a stable check. Until step 10 a trial tries its lock once; if another command holds it, a criterion is recorded as `busy` and a question isn't asked.
- **Budgets of its own.** Trials have a budget of calls and one of units, each the size of today's, so they take none from a stable use later in the command. `trial_checks_leave_stable_uses_their_calls` shows it with four experimental criteria beside a stable question, in a second case with a stable criterion in the next state, and in a third with a trial check that uses all 32 units before a stable unit check in the next state.
- **Several trials held at once**, as with an experimental check and an experimental question in one state: none replaces another, the next event takes all their records in the order they were made, and the later trial uses the lock the first one still holds. `two_trials_in_one_command_are_both_recorded_in_order` shows it for such a state.
- **Nothing else shared.** Trial criteria are taken out of the gates before these are substituted and run. A `{{KEY}}` that a trial-only check can't resolve is recorded as `extraction_failed` and stops nothing, and its command isn't recorded with the tick's command outcomes. `a_trial_check_that_cannot_run_changes_nothing_for_a_stable_one` puts such a check beside a stable one and shows that the stable check is still graded and the response is the same as on `stable`.
- **A trial's timeout is tested by koto's record.** In `tests/classifier_stability.rs` the timeout case leaves `the_agents_record_holds_the_trials_answer` and becomes `a_trial_that_timed_out_is_recorded_as_asked`, for both levels. It requires exactly one `decider_consulted` record with `koto.decider.outcome` `error` and `koto.decider.error_class` `timeout`, and doesn't read the stand-in's count of requests, which a slow machine can raise late. koto writes that class only for a request it has started, so the test still fails if koto never asks; the step shows that once with the request left out. The other cases keep the stand-in's count.
- **The records of a request with two questions are counted.** `two_questions_in_one_trial_leave_one_consulted_record`, taken out of the same test, requires exactly one `decider_consulted` record beside the two `decider_field` records, each with the level.

Today's holder keeps one trial, a second one can't take the lock again, and the holder is made after the engine's append closure. The detailed entry says how each changes and is reviewed before anything is built. If a stable use can't be kept free of a trial this way, the plan's owner is told first.

**What moved to the second plan**, because nothing before it can show it, or
because only it changes the file:

- that a trial's record is in the log directly before the tick's own event, in one
  write, and is dropped when another process has ended the visit;
- that a cloud-backed session gets as many requests on `experimental` as on
  `stable` with the records written, which
  `a_recorded_trial_sends_the_bucket_no_extra_request` shows (step 10 shows it
  only with the records dropped, and until then the pull request says so), and that
  a failed command answers the same on both;
- what happens when a record can't be written, whole or in part;
- the comment on `read_events_local` in `src/session/cloud.rs`, which says that
  `decider.lock` is never held across a network round trip: the second plan makes
  it say what is true, also for a stable use's own reads and appends;
- that a `koto next` that succeeds gives the same answer on both settings when an
  extraction command runs `koto context get`;
- in `src/action.rs`, the comment on `run_shell_command_within`. It gets a
  sentence that a command which prints something else on SIGTERM leaves the start
  of a credential before it readable, as in a background run, and it names what an
  earlier command of koto left as something that can be below koto;
- in `tests/command_within_limit.rs`, a test that the start of a credential is
  masked whenever koto ends the command or what it left behind, and left alone
  when koto ends nothing; a chain test that starts fewer processes, shown to fail
  still without the change it guards; and a message that doesn't blame an earlier
  test for a child that came from outside;
- in `tests/background_output.rs`, the subreaper setting is put back when a run
  panics, and the cleanup compares the start time before it kills a pid.

Steps 8 to 12 show the rest, in a session on this machine only: which uses are
asked, what each record holds, the states and responses, the time limit, and the
one warning when a command ends with records still held. One test of step 10 uses
a cloud-backed session against a stand-in bucket instead: a context key that is
only in the bucket isn't fetched for a trial, and the trial's record says the
input was unavailable. Nothing in the guide or the report moves, apart from the
owed-push difference, if it's described.

**How the pull request stays a draft.** `/execute` finalizes the documents and
marks the pull request ready once every step has ended without a failure. A step
that is still one line, or one that its worker decides to stop, also ends that
way, so neither holds the pull request back. An open question does. So when step
14 comes up and the append path isn't on the branch, its worker builds nothing,
raises one question to the session that started the run ("Is the second plan's
append path on this branch?") and ends waiting on it. It doesn't decide to stop.
The run then ends waiting too, and changes neither the documents nor the draft.
Whoever details step 14 keeps this in its text.

The second plan gets a topic of its own and doesn't name the design as its source,
because `/plan` takes a design only while it's Accepted and this plan moves it to
Planned. It's built on the same branch and in the same pull request, in a run
started on this branch, in the fleet that owns the pull request, with
`--interactive`, never `--auto`, so that it pauses before it finalizes, and that
run isn't resumed. Its plan file is removed in a commit of its own once its steps
are on the branch. Then the question is answered, this plan's run goes on, `main`
is merged once more, and step 14 is detailed and built. Only this plan's run
finalizes the documents and marks the pull request ready.

**Expected size of the riskiest part.** This is an estimate from reading the code,
without blank lines and comments:

| Part | Files | Code | Tests |
|---|---|---|---|
| Step 7, ending processes | 4: `src/action.rs`, two test files and a name in the macOS job's list | about 280 lines, at most 300 | about 530 lines, at most 540 |

Work on a part stops when its code or its tests pass the number given as the most, or when it needs a source file that isn't listed. The plan's owner is told
what grew and why, and the work goes on only after an answer. A smaller first
version is then one of the choices.

**How the release note opens.** The changelog entry and the release note start
with this text, before anything about the new setting:

> After this upgrade, automatic answers that act today stop acting. If you turned the
> classifier on with `KOTO_DECIDER=auto` or `decider.mode = "auto"`, koto no longer
> asks it a question or a check whose template doesn't say `stability: stable`. The
> agent answers those questions itself, and a check that used to hold a step no
> longer holds it. No setting of yours brings the old behaviour back: the template
> has to mark the use `stability: stable`, in place of its old `auto` or `veto` mode.
> If the template isn't yours, ask its owner to do that, or start your sessions from
> your own copy with the uses marked.
> `KOTO_CLASSIFIER_STABILITY=experimental` asks these uses again, but only to record
> the answers. They don't act.
