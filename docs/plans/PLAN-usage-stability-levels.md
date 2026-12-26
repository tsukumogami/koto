---
schema: plan/v2
status: Active
execution_mode: single-pr
split_mode_source: none
tracking_level: none
upstream: docs/designs/DESIGN-usage-stability-levels.md
milestone: "Stability levels for classifier uses"
step_count: 15
---

# PLAN: Stability levels for classifier uses

## Status

Active

## Scope Summary

Each use of the classifier in a koto workflow gets a level, `stable` or
`experimental`, and each user a setting for the levels they accept: `stable` (the
default), `experimental` or `none`. A stable use is asked and may act. An
experimental one is asked only on the `experimental` setting, is recorded beside
the agent's decision, never acts, and adds at most 2,200 ms to a command. A use
without a level counts as experimental. Old settings keep working and never let
more through than before.

The work is done when every acceptance criterion of
`docs/prds/PRD-usage-stability-levels.md` holds, not only those written out below.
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
the step whose behaviour they cover, and step 14 checks the documentation as a
whole.

The parts aren't safe alone, so all steps land in one pull request. Until step 8 no
experimental question is asked on any setting, and until step 9 no experimental
criterion. An experimental answer never acts at any point.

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
| 13 | R18, R20 to R22 (how a trial's record is written) |
| 14 | R30 to R32 |
| 15 | R2, R5, R10, R11, R15, R28, R29, and every criterion of the PRD read once more |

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

With `none` in effect and a key set, a `koto next` that reaches a state holding a use prints one line on standard error that names the place and, for an old value, the new setting; no other command, state or setting prints it (R17).

### Step 4: a template whose level can't do what it says doesn't compile

`koto template compile` refuses a level beside an old mode and a stable question with an answer that could never act or that breaks a safety rule, and each message says what to write instead; an answer marked `never` compiles beside either level (R6 to R9).

### Step 5: no older koto asks a use that names a level

Real binaries of 0.12.2, 0.59.1 and the latest release (0.63.0 or later), with a key and `KOTO_DECIDER=auto`, send no request for a template that names a level, and the last two continue a session the new koto started, with `shadow` and then `auto`, without asking or acting on a use that names a level, while an unnamed one is asked as before, also in a state that holds both; a stable check that such a session waits at passes there without asking, whether its command succeeds or fails; the output is shown in the pull request, and step 15 runs it once more with a session that holds a trial's records (R28, R29).

### Step 6: every exported record of a stable use shows its level

Each of the six record kinds that describe a consultation, a verdict, a handover or an answer carries `koto.classifier.stability` as `stable` for a stable use, the agent's record shows a stable answer that didn't act beside the agent's own, existing attributes and records written by the previous release read as before, and `docs/reference/run-journal.md` and `docs/reference/signal-contract.md` say what a trial check's verdict is compared with; steps 8 and 9 add `experimental` where they write such a record (R23 to R26, R30).

### Step 7: a command that runs past a given limit is ended with what it started, and nothing else is

`run_shell_command_within` returns at most 200 ms after its limit and leaves no process of the command behind on Linux when koto had no other processes below it at the start, one that left the process group or ignores SIGTERM included, on macOS none of its process group, while a server that was already running below koto is left alone with its child process, and the extraction command of a stable use keeps today's limits, all shown with real processes; its expected size is in the Implementation Sequence (R20).

### Step 8: on the experimental setting a question is asked and recorded while the agent decides

With `KOTO_CLASSIFIER_STABILITY=experimental`, an experimental or unnamed question is asked, the states and responses are the same as on `stable` whatever the classifier answers, and the agent's exported record holds the classifier's answer beside the agent's, or `no_answer` (R11, R18, R23, R24); this step also adds `append_event_with` in the simple form that the Implementation Sequence describes, which steps 8 to 12 build on until step 13, and its callers already handle a held record that was written, dropped or failed.

### Step 9: on the experimental setting an experimental criterion is graded and recorded, also beside a stable one

With `KOTO_CLASSIFIER_STABILITY=experimental`, an experimental or unnamed criterion leaves its verdict, or the reason for none, in the journal and never holds the state, in a check of its own or beside a stable criterion that still blocks (R1, R4, R9, R11, R19, R24, R25).

### Step 10: trials add at most two seconds to a command and take nothing from a stable use

For a provider that never replies, a held trial lock, an extraction command that sleeps for a minute, and all three together, `koto next` on `experimental` ends at most 2,500 ms later than on `stable` with the same states and responses and leaves no lock held and no process of the extraction command behind; 500 ms are kept for a state's questions, an experimental check and an experimental question in one state are both asked, a trial reads context from this machine's copy only, a held trial lock costs nothing on `stable`, and a stable use is asked, retried and recorded exactly as on `stable`; a command that ends in an error after a trial gives the same error as on `stable`, loses the trial's records and says so in one warning, and the next one may ask again (R18, R20 to R22).

### Step 11: a trial that ran out of time or calls leaves a record that says so

A question or criterion that wasn't asked in time is recorded as `not_asked` with `not_asked_in_time` or `cap_spent`, apart from one that was asked and timed out; the question isn't asked again on the visit, a criterion may be, and a real consultation on the visit wins over a `not_asked` one in the agent's record (R21, R23).

### Step 12: the report compares trials with the agent and leaves unasked ones out

`koto decider report` counts stable, experimental and unnamed records as today, shows the `not_asked` ones in a column of their own outside its comparison, and speaks of making a use stable as a maintainer's decision; its fixture run works on `stable` and `experimental`, needs a key, and is refused on `none` with the new setting's name (R26, R27).

### Step 13: a trial's record travels in the same write as the tick's own event

Starts only when koto#1325, koto#1199 and koto#1319 are on `main` and `main` is merged into the branch, and is one commit of its own with its tests: held records go into the log under the same hold of its lock and in the same batch, directly before the tick's next event, with no wait for a lock and no bucket request of their own, they are dropped when another process has ended the visit, records that can't be written leave no part of a line and the event is still written, a refused event leaves no held record in the log either, a trial doesn't change whether a failed `koto next` answers with its own error or with `push_owed`, apart from the one case the Implementation Sequence names, and an append with nothing held writes the same bytes, takes the same locks and sends the same requests as before; five named tests show it, as the Implementation Sequence says (R18, R20 to R22).

### Step 14: someone who follows the guide or the koto skills sets a level and a setting correctly

User documentation: the guides, reference pages, `docs/workspace-layout.md`, the koto-author, koto-user and koto-adhoc skills and the changelog entry, whose opening is given in the Implementation Sequence, describe levels and the setting and cover the four points of R32, the guide says next to the advice to raise the minimum version that a stable check passes without asking on an older koto that continues a newer session, and that a check koto leaves out under `none` or without a key, or that an older koto doesn't ask in a newer session, proves nothing, so one that must hold can't rely on the classifier alone, the guide and the release note say that koto ships with no use marked stable, so nothing is asked on the default setting until a template marks one, while `experimental` does ask, no page still says that a mode decides whether an answer acts, and the rewritten evals and one new one pass with their results in the pull request (R30 to R32).

### Step 15: the sample workflow does what each setting promises

The PRD's sample workflow, run in a throwaway home with a key once with nothing set and once for every row of the settings table (`stable`, `experimental` and `none`), gives the requests, routes and records its acceptance criteria list, and step 5's run is repeated with a session that holds a trial's records; `main` is merged once more before the pull request, the output is shown there, and every criterion of the PRD is ticked with the test or run that shows it, the 28 rows of old settings by their tests from step 2 (R2, R5, R10, R11, R15, R28, R29).

## Implementation Sequence

Steps 1 to 12 run in order and need nothing that isn't on `main` today. Steps 5, 6
and 7 don't need each other, and step 7 needs no other step. Step 13 waits for
other changes, described next, and step 14 can go before it. Step 15 is last.

Step 3 and the later ones are one line each. The plan's owner details each when
the step before it is done, from what that step showed, and takes its criteria
from the PRD's list and from the deliverables of the design's phases. Three things
can change a later step. If an older koto in step 5 behaves otherwise than the
design says from reading its code, the compiled form of step 1 has to change. If
the limit in step 10 can't be held, the design is changed first. And a tick that
succeeds without a further event after a trial would break the way steps 8 and 9
write their records.

**What step 13 waits for.** koto#1325, koto#1199 and koto#1319 land on `main`
before this change; the first is there already. If koto#1332, and then koto#1331
and koto#1334, are ready at the same time, they go first too. `main` is merged
into the branch before step 13 starts and again before the pull request. The way
records are appended is settled only against a `main` that holds koto#1199,
because that one changes how koto counts a command's own writes and reports a push
that is owed.

**What the other steps use until then.** Step 8 adds `append_event_with(held,
event)` to the session trait. Each held record comes with the visit it was made on
and its own time. The method returns the event's own result and says for each held
record whether it was written, dropped or failed. A held record is handed over
once, whatever the result. The default body calls today's `append_event` for each
held record and then for the event, never drops one, and goes on to the event when
a held record fails. Steps 8 to 12 call only that method. Their callers handle all
three results from the start: a line goes into the local ledger only for a record
that was written, which a test shows with a store that answers "dropped" and
"failed". With the default body the records are there and in the right order, but
one after the other. Step 13 overrides the method in the local and the cloud store
and changes no caller, so its commit can be redone on a new `main` without
touching another one. The change doesn't merge with the default body in use for
either store: the first named test below fails with it, for each store.

**What koto#1199 asks of step 13.** With it, a command that fails answers
`push_owed` when it may have written something itself, and with a conflict also
when it hasn't. It counts an append as its own write once, before the line goes
in, and takes that back when the append is refused. It also counts every command
of the workflow it starts, and every write request to the bucket that isn't the
push of an older write. So step 13 has three things to keep:

- The held records and the event are one append: one count, one mark for the
  bucket and one write of one buffer. When that write fails, the log is cut back
  to where it was and the event is written alone, with the next free sequence
  number. When the log can't be cut back, the event isn't written and the append
  fails as one does today. When the write succeeds and only the sync to disk
  fails, nothing is cut back or written again: the lines stay in the log, the
  append returns the sync's error as it does today, it still counts as this
  command's own write, and the held records are reported as failed.
- The three checks that can refuse an append (the session was superseded, is
  another one under the same name, or belongs to another store) run before the
  buffer is written, for the event and for each held record. An event that is
  refused takes the held records with it. A `context_read` isn't refused by them,
  so a held record that is refused is dropped and that event is still written. A
  record written ahead of a refused event would be in the log while the command
  says it wrote nothing.
- A trial's extraction command isn't counted as a started command. On `stable` it
  doesn't run, so counting it would turn the command's own error into `push_owed`
  whenever another writer owes a push. One that a stable criterion needs is
  counted as on `stable`. What such a command writes by itself isn't answered for;
  the guide says that these commands must only read.

One difference stays and is accepted. An extraction command that runs `koto
context get` can put a `context_read` into the session's log, as it does today for
a check that acts. If `koto next` then fails and that read can't be pushed, the
line about the owed push appears on `experimental` and not on `stable`, and a
conflict met by that push is the answer instead of the command's own error. The
guide says so and advises a plain file for the command of an experimental
criterion.

A record that is dropped was never counted or marked, so a command that ends in an
error after a trial answers as on `stable`.

**What the five named tests of step 13 show.**

- `trial_record_travels_with_the_ticks_own_event` runs for a local and for a
  cloud-backed session, the second against a stand-in bucket with koto#1199 in the
  branch, on a tick that asks a trial and moves on and on one that stops for the
  agent. The trial's record is directly before the tick's own event, which is the
  transition or the record that the directive was shown, and carries the visit it
  was made on. The store counts one write and one hold of the log's lock for both.
  The bucket gets them in one upload and as many requests as on `stable`. The
  upload is then left unconfirmed in two ways: the bucket stored it and the reply
  was lost, and it stored nothing. Each time `koto next` gives the same exit code
  and the same answer as on `stable`, apart from times. After the bucket answers
  again and `koto next` has run once more, the log here and the one in the bucket
  hold that event, with its sequence number, once and that trial's record once. A
  tick that stops again adds a new record that the directive was shown, as on
  `stable`.
- `append_with_nothing_held_is_unchanged` compares an append with nothing held to
  a fixture recorded from the commit before step 13 and kept in step 13's own
  commit, for both stores: the bytes in the log, the marks for what the bucket is
  owed, the requests and the order of the locks, with times and ids made equal. It
  covers a tick's first append, a later one and one whose upload fails.
- `trial_record_is_dropped_when_another_process_ends_the_visit`: the visit ends
  after the trial's call, while the tick waits for the log's lock. The log holds
  no record of the trial, and the tick answers as on `stable`.
- `held_record_that_cannot_be_written_leaves_the_event_alone`: the write fails
  when part of the buffer is in the file. The log then has no part of a line, the
  tick's own event is there with the next free sequence number, and `koto next`
  answers as on `stable`. A second `koto next` reads the log and goes on. A log
  whose last line had no newline is covered too. In a second case only the sync
  fails: record and event are in the log once each, no line goes into the local
  ledger, and `koto next` answers as it does on `stable` when that sync fails.
- `failed_tick_answers_the_same_with_and_without_a_trial` runs in a cloud-backed
  session that owes the bucket another writer's push, with a trial whose
  extraction command runs, on `experimental` and on `stable`. Exit code, answer
  and the line about the owed push are the same on both settings in each of these
  cases:
  - The command ends in an error before its next event, and has written nothing
    and started no other command before. Both settings give the command's own
    error and not `push_owed`. A marker file shows that the extraction command ran
    on `experimental` only, and the log holds no record of the trial.
  - The same, but the tick's next event is refused, once for each of the three
    checks. The answer is the refusal.
  - A stable and an experimental criterion share the extraction command, and the
    command ends in an error before its next event. Both settings answer
    `push_owed`.
  - The tick's event can't be written.

If the first one can't be met on a `main` with koto#1199, step 13 stops and the
reason goes to the plan's owner. No other way of writing the records is tried
first.

**Expected size of the two riskiest parts.** These are estimates from reading the
code, without blank lines and comments:

| Part | Files | Code | Tests |
|---|---|---|---|
| Step 7, ending processes | 2: `src/action.rs` and one test file | about 200 lines | about 250 lines |
| Step 13, the append path | 8: `src/action.rs`, `src/session/mod.rs`, `src/session/local.rs`, `src/session/cloud.rs`, `src/engine/persistence/append.rs`, `src/telemetry/mod.rs` and two test files | about 250 lines | about 750 lines |

Work on a part stops when its code or its tests pass one and a half times their
number, or when it needs a source file that isn't listed. The plan's owner is told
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
