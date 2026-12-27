# work-on extension: koto

koto's verification map for shirabe's `/work-on` definition-of-done gate. Schema:
`skills/work-on/references/verification-map.md` in the shirabe repo. The default runs only when
no entry matches any changed file. The plugin checks copy the bodies of the scripts under `scripts/ci/` that
`validate-plugins.yml` and `eval-plugins.yml` run through their lists (`scripts/ci/validate-plugins.list`,
`scripts/ci/eval-plugins.list`), and step bodies from `run-evals.yml`; each points back here: change each pair together. Deliberate differences, and
checks PR CI does not run, are marked. Paths that carry behavior where no command here checks
what they do have their own entry at the end, which makes the gate cannot-verify rather than
letting the default pass them; this file is knowingly left to the default, since halting every
map edit would make the map painful to maintain. This file is `@`-imported on every `/work-on`
run, so it stays short; the reasons are in its commit history.

**The gate itself reads `verification-map.json` beside this file, not this list; change the two
together.** The JSON carries only the commands PR CI runs, plus the decider purity check on
source changes. It has no entry for `.github/**`, `scripts/**` outside the files entries below name, `test/functional/**`,
`.tsuku-recipes/**` or `benches/**`-only checks, so a change confined to those paths falls to its
default list and passes the gate without the checks this file names for them: run those by hand.
For `scripts/ci/**` the JSON runs the first two commands of that entry below, the two test scripts. The third, `scripts/check-workflow-reservations.sh`, is run by hand like the rest: the JSON can't read its exit 1 as cannot-verify.
A command's `hosted` names the PR CI jobs that run all of it, so a run may leave it to them. `tests/verification_map_hosted.rs`
holds each name to its workflow and suite list. Each test partition runs a share, so a command they cover names every one.
`evals-exist` and `session-start-workflows-hook` name none: their jobs skip drafts and some paths that select them.
Each JSON command runs through `scripts/without-session-env.sh`, which removes `KOTO_SESSIONS_BASE`,
every `KOTO_SESSION_*` variable, `KOTO_ANCHOR`, `KOTO_DISPATCHER_ANCHOR`, `KOTO_DISPATCHER_PREFIX`, `KOTO_AUTHORITY`,
`CLAUDE_CODE_SESSION_ID`, `KOTO_WORKFLOWS_DIR`, `KOTO_TICK_SESSION`, `KOTO_WORKFLOWS_HOST_SESSION`,
`KOTO_DECIDER`, `KOTO_DECIDER_API_KEY` and `KOTO_DECIDER_ENDPOINT` and refuses to start the command
while any is still set, since the koto driving the gate or the session around it can set them. Each JSON command that runs `cargo`, directly or through a script, also gets three settings from `env`
right after that script. `CARGO_INCREMENTAL=0` leaves no `target/debug/incremental/` behind, and
`CARGO_PROFILE_DEV_DEBUG=line-tables-only` and `CARGO_PROFILE_TEST_DEBUG=line-tables-only` drop most debug info
but keep file and line in backtraces. Give every such command the same three: one that differs makes cargo keep
a second build of the same crates. They sit in the command because an exported variable would not reach the
suite, since koto runs a session's commands with a fixed environment; a plain `cargo build` is unaffected. The
commands below are listed without either prefix.

## Verification map

- `src/**`, `tests/**`, `test/functional/fixtures/**`, `benches/**`, `koto-stability-tests/**`,
  `koto-session-reader/**`, `koto-session-list/**`, `build.rs`, `Cargo.toml`, `Cargo.lock`, `README.md`, `CLAUDE.md`, `scripts/without-session-env.sh`,
  `scripts/run-tests.sh`, `scripts/run-tests_test.sh`, `.config/nextest.toml` -> every default command below
- `plugins/**`, `.claude-plugin/**`, `scripts/check-evals-exist.sh`, `scripts/check-inline-evidence.sh`,
  `scripts/check-inline-evidence_test.sh` -> all of:
  - `cargo test --locked --test doc_names` and `cargo test --locked --test plugin_hooks_shape` (the two Rust tests that read `plugins/`, two map commands)
  - `bash scripts/check-evals-exist.sh`
  - `bash scripts/check-inline-evidence_test.sh` (the `inline-evidence` entry of `validate.yml`'s `static-checks` job)
  - `for d in $(find plugins/*/skills/*/ -maxdepth 0 -type d 2>/dev/null); do test ! -f "$d/hooks.json" || exit 1; done`
  - `P=plugins/koto-skills/.claude-plugin/plugin.json && test -f "$P" && jq -e ".name and (.name | length > 0)" "$P" >/dev/null && jq -e ".version and (.version | length > 0)" "$P" >/dev/null && jq -e ".skills and (.skills | length > 0)" "$P" >/dev/null`
  - `M=.claude-plugin/marketplace.json && test -f "$M" && jq -e ".name and (.name | length > 0)" "$M" >/dev/null && jq -e ".owner and (.owner | length > 0)" "$M" >/dev/null && jq -e ".plugins and (.plugins | length > 0)" "$M" >/dev/null`
  - `cargo build --release && K="${CARGO_TARGET_DIR:-target}/release/koto" && { test -x "$K" || { echo "no koto binary at $K" >&2; exit 1; }; } && T=$(find plugins/koto-skills/skills/ -path "*/koto-templates/*.md" ! -name "*.mermaid.md" -type f) && test -n "$T" && printf "%s\n" "$T" | xargs -r -n1 "$K" template compile` (unlike CI: fails on an empty list, so it can't pass having compiled nothing; the CI script unsets `KOTO_HOME` and every `KOTO_SESSION_*` variable first, which this copy doesn't)
  - `cargo build --release -q && ( K="${CARGO_TARGET_DIR:-target}/release" && { test -x "$K/koto" || { echo "no koto binary at $K/koto" >&2; exit 1; }; } && S=$(mktemp -d) && mkdir -p "$S/mock" && printf '{"schema_version":1,"workflow":"mock","template_hash":"abc123","created_at":"2025-01-01T00:00:00Z"}\n{"seq":1,"timestamp":"2025-01-01T00:00:00Z","type":"workflow_initialized","payload":{"template_path":"mock","variables":{}}}\n{"seq":2,"timestamp":"2025-01-01T00:00:00Z","type":"transitioned","payload":{"from":null,"to":"test-state","condition_type":"auto"}}\n' > "$S/mock/koto-mock.state.jsonl" && export PATH="$(cd "$K" && pwd):$PATH" && export KOTO_SESSIONS_BASE="$S" && bash plugins/koto-skills/hooks/stop-workflows.sh 2>/dev/null | grep -q "Active koto workflow detected" && export KOTO_SESSIONS_BASE=$(mktemp -d) && test -z "$(bash plugins/koto-skills/hooks/stop-workflows.sh 2>/dev/null || true)" )` (like CI, finds the binary through `CARGO_TARGET_DIR` and fails if none was built, so it can't test an installed koto; the CI script unsets `KOTO_HOME` and every `KOTO_SESSION_*` variable first and gives koto a scratch `HOME`, while this copy does neither and runs koto with the caller's `HOME`)
  - `cargo build --release -q && K="${CARGO_TARGET_DIR:-target}/release" && { test -x "$K/koto" || { echo "no koto binary at $K/koto" >&2; exit 1; }; } && PATH="$(cd "$K" && pwd):$PATH" bash plugins/koto-skills/hooks/test/session-start.test.sh` (unlike CI, reports the hook's 95th-percentile time without enforcing the 300 ms bound unless `CI` or `KOTO_HOOK_TIMING=enforce` is set)
  - `bash plugins/koto-skills/hooks/test/session-start-workflows.test.sh` (needs `jq` on the PATH)
  - `cargo build --release -q && K="$(cd "${CARGO_TARGET_DIR:-target}/release" && pwd)/koto" && { test -x "$K" || { echo "no koto binary at $K" >&2; exit 1; }; } && KOTO_BIN="$K" bash plugins/koto-skills/hooks/test/pre-tool-use-agent.test.sh` (needs `jq` on the PATH; the agent-hook part brings its own stub koto, but the wait-hook part runs a real koto, so it needs the build; like CI, it runs the release binary)
- `docs/**` -> all of:
  - `cargo test --locked --test doc_names` and `cargo test --locked --lib shipped_spec` (the only tests that read `docs/`)
  - `B=$(git merge-base origin/main HEAD) && git diff --name-only --diff-filter=ACMR "$B" -- :/docs/ | grep -vE "(^|/)(evals|tests)/fixtures/" | xargs -r shirabe validate --visibility=public` (errors out when `origin/main` is missing: that is cannot-verify, not a failed change)
  - `shirabe validate --visibility=public --lifecycle . --mode=draft` (not `ready`: an in-flight `/execute` chain keeps its PLAN, which the ready posture rejects)
- `scripts/run-evals.sh`, `scripts/run-evals_test.sh`, `scripts/classify-eval-session.py`, `scripts/without-session-env.sh` ->
  `scripts/run-evals_test.sh` (the `run-evals` workflow's step)
- `scripts/run-tests.sh`, `scripts/run-tests_test.sh` -> `bash scripts/run-tests_test.sh`
  (the `run-tests-test` entry of `scripts/ci/static-checks.list`; builds a throwaway crate offline, so it needs cargo)
- `scripts/check-test-crate-rules.sh`, `scripts/check-test-crate-rules_test.sh`, `scripts/pre-commit`, `tests/fixtures/test-crate-rules.txt` ->
  `bash scripts/check-test-crate-rules_test.sh` (the `test-crate-rules` entry of `scripts/ci/static-checks.list`; needs git)
- `test/functional/**` -> `make -C test/functional test-functional` (not in PR CI: the Go feature suite)
- `benches/**`, `Cargo.toml`, `Cargo.lock` -> `cargo bench --no-run` (not in PR CI: `cargo test` does not build bench targets)
- `.tsuku-recipes/**` -> `tsuku validate .tsuku-recipes/koto.toml` (not in PR CI: CI's step calls `tsuku recipe validate`, a subcommand tsuku does not have, and skips; it checks structure only, so a download or checksum change passes it)
- `.github/workflows/validate.yml`, `.github/workflows/run-evals.yml` -> both of, with
  `actionlint`, `yq` and `jq` installed first (`tsuku install actionlint yq jq`; if any can't be
  installed, the outcome is cannot-verify):
  - `scripts/check-workflow-reservations.sh`. It exits 1, printing why, for each change a person
    must still approve, and exit 1 here means cannot-verify, as for the next entry, not failed.
    It flags a changed trigger. It flags any change to a job that uses secrets, compared whole,
    step bodies included. It flags an added or removed line naming `secrets`, `permissions:`,
    `pull_request_target`, `continue-on-error`, an `if:` with `false`, an `|| echo`, `true`, `:`,
    `exit` or `{` fallback, or a call to another workflow. It flags a job dropped from the
    `validate` job's `needs:`, a needed job whose result that job doesn't check, and an
    unreadable base. Adding an ordinary job, in `needs:` and the result check, passes. It doesn't
    judge other logic, such as a rewritten `if:` or a job without secrets that stops testing
    anything. The reviewer reads that in the section below.
  - `SHELLCHECK_OPTS=--severity=warning actionlint` (not run by CI). It lints every workflow's
    syntax, expressions and `run:` shell. It doesn't check what a workflow's logic does.

  A workflow qualifies for this entry when its `pull_request` trigger has no `paths:` filter, or
  one that lists its own file. Every pull request to `main` that changes it then runs the changed
  version in that PR's CI, which is what exercises its logic. A PR against another base runs
  neither workflow, and `validate.yml`'s `cloud-integration` job and the `check-artifacts` entry of its `static-checks` job skip drafts.
  `validate.yml` passes storage secrets to `cloud-integration`, and a same-repository branch's
  run uses the edited file, so the check keeps any change to that job with a person.
  `lifecycle.yml` and `validate-pr-body.yml` don't qualify: they call shirabe's reusable
  workflows at `@main`, so a PR's CI never runs changed logic for them. The PR's reviewer reads a
  `## Workflow changes` section in the reviewer part of the description (below `---`). It names
  each changed workflow and what its logic now does, and states any change to secrets,
  permissions or `needs:` (or "None"). A maintainer approves it before merge. A new workflow stays
  in the next entry until someone checks its `on:` block against this rule and adds it here. The
  check script itself is under `scripts/**`, so a change to it stays with a person too.
- `scripts/ci/**`, `scripts/check-workflow-reservations.sh`, `scripts/check-workflow-reservations_test.sh` -> all of
  (most of the checks PR CI runs are entries of `scripts/ci/*.list` or scripts beside them, not jobs of a workflow, so a
  check can go quiet with no workflow line changed):
  - `bash scripts/ci/run-suites_test.sh` (the `run-suites-test` entry of `validate.yml`'s `static-checks` job). Besides
    the runner's own cases it pins every list's entry names on each event, so a deleted list line or an entry taken
    off an event fails, and it fails an entry whose command falls back to something that always succeeds.
  - `bash scripts/check-workflow-reservations_test.sh` (the `workflow-reservations-test` entry of the same job; needs `yq` and `jq`).
  - `scripts/check-workflow-reservations.sh`, as in the previous entry: exit 1 means cannot-verify. For this path it
    prints an added or removed line under `scripts/ci/` that matches the same pattern (an `|| true` on an entry's
    command or in a check script, for one), an entry or a list the base had and the head lacks, and an entry that no
    longer runs on an event it ran on.

  These paths are also in the next entry: the commands above check that no check was dropped or made to pass
  without working, not what each check script does.
- `.github/**` (except `.github/pull_request_template.md` and the two workflows in the previous
  entry); `install.sh`; `scripts/**` (except `scripts/check-evals-exist.sh`, `scripts/without-session-env.sh`, the two
  run-tests files, the two inline-evidence files, the two test-crate-rules files, `scripts/pre-commit` and the three run-evals files above); `.release/**`; `.goreleaser.yaml`; `.cargo/**`;
  `plugins/koto-skills/hooks/*.sh` (except `session-start.sh`, `session-start-workflows.sh` and `pre-tool-use-agent.sh`, which the session-start and agent-hook suites in the `plugins/**` entry run); `.claude/settings.json` -> no local check exists. Still run
  every other selected command; if one fails the outcome is failed, otherwise it is cannot-verify:
  no command here checks what these files do and most are not read by PR CI either, so the run
  stops for a person to check them. (shirabe's schema has no form for such an entry yet:
  tsukumogami/shirabe#373.)

### Default verification command (when no map entry matches; all must pass)

Five of the checks `.github/workflows/validate.yml` runs on every PR, which point back here;
change both together. Its other checks (audit, the tsuku install, cloud integration,
leftover-artifact checks) are left out on purpose. The two test commands run through
`scripts/run-tests.sh`, which uses cargo-nextest's `ci` profile from `.config/nextest.toml` (one
process per test, as the `tests-partition` jobs and the `stability-tests` entry of the `debug-suites` job do) when a cargo-nextest at or above
that file's `nextest-version` is installed, and otherwise says so on stderr and falls back to
`cargo test --locked --no-fail-fast ... -- --test-threads=1`, which runs every test binary even
after one fails. CI's `tests-partition` jobs also add coverage and
`--all-features`; locally the suite runs without either. Like CI, the test, doctest and clippy
commands name `koto` and `koto-session-reader`, since cargo without `-p` runs only the root
package, and the test and clippy commands name `koto-session-list` too, which has no library and
so no doctests; `run-tests.sh` given arguments skips the doctests, which have their own command.

- `bash scripts/run-tests.sh -p koto -p koto-session-reader -p koto-session-list`
- `cargo test --locked --doc -p koto -p koto-session-reader`
- `bash scripts/run-tests.sh -p koto-stability-tests`
- `cargo fmt --check`
- `cargo clippy -p koto -p koto-session-reader -p koto-session-list --all-targets -- -D warnings`

### Build output

The JSON's top-level `build_output` lists `target/`, the tree the cargo commands above build into. Verification
never reads it. shirabe removes the listed paths from a finished run's worktree only on a workspace that
turns the cleanup on in an untracked `CLAUDE.local.md`, and reads the list at the merge base, so a branch
can't change what its own run removes.
