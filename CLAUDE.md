# koto

Workflow orchestration engine for AI coding agents. Enforces execution order through a state machine, persists progress atomically, and makes every state transition recoverable.

## Repo Visibility: Public

## Repository Structure

```
koto/
├── src/             # Crate root: library plus the binary entry point
│   ├── main.rs      # CLI entry point (a shim over src/cli)
│   ├── engine/      # State machine and advance loop
│   ├── template/    # Template parsing and compilation
│   ├── gate.rs      # Gate evaluators (command, context-exists, context-matches)
│   └── cli/         # CLI subcommands and JSON output types
├── plugins/         # Agent skill plugins
│   └── koto-skills/ # koto-adhoc, koto-author, and koto-user skills
├── docs/            # Design docs, PRDs, guides
├── test/            # Functional tests (Gherkin scenarios + fixtures)
└── .github/         # CI/CD pipelines
```

## Quick Reference

```bash
# Build
cargo build --release

# Test (unit + integration)
cargo test

# Functional tests
cargo test --test integration_test

# Lint
cargo clippy --all-targets -- -D warnings && cargo fmt --check
```

## Key Points

- All Rust code must pass `cargo fmt` and `cargo clippy`
- CI runs tests and linting on every PR
- Templates are markdown files with YAML frontmatter
- State files are written atomically to prevent corruption
- `wip/` must be empty before merging to main (CI enforces this)
- Never add AI attribution or co-author lines to commits or PRs
- Lessons from past failures cover session removal, storage backends and test isolation; read `docs/lessons/README.md` when an investigation reaches one of those areas

## Names must resolve

`cargo test --test doc_names` checks that every `koto <verb>` and every
repo-relative path written in code font, across `src/` and the user-facing
docs and skills, refers to something that exists. Verbs resolve against the live
clap tree, so nothing here is a list anyone maintains.

It exists because v0.12.0 shipped an error message telling users to run a
`koto session` verb that didn't exist then (rebind), past fmt, clippy, the full
suite, and CI. When it fires, the output names the token, where it is, and what to do.
A name that is deliberately not built yet goes in `tests/doc_names.allow` with a
reason and an issue -- deleting the check is not the remedy, and a record that
stops matching is itself reported. `tests/doc_names.rs`'s header says what it
deliberately ignores and why; `tests/doc_names_evidence.md` carries the proof
that it catches the v0.12.0 case.

## koto-skills Plugin Maintenance

Three skills in `plugins/koto-skills/skills/` guide agents authoring and running koto-backed workflows. They drift silently when koto changes without a corresponding skill update.

| Skill | Path | Scope |
|-------|------|-------|
| `koto-adhoc` | `plugins/koto-skills/skills/koto-adhoc/` | Guides agents decomposing a one-off task and running it without a committed template |
| `koto-author` | `plugins/koto-skills/skills/koto-author/` | Guides agents writing koto templates |
| `koto-user` | `plugins/koto-skills/skills/koto-user/` | Guides agents running koto-backed workflows |

**After completing any source change in `src/`, assess all three skills before closing the work:**

1. **Broken contracts** -- read the diff and each skill, then ask: does anything the skill currently documents no longer match the code? Look for changed flag names, renamed fields, removed subcommands, altered response shapes, or behavior that works differently than described.

2. **New surface** -- ask: does this change add CLI flags, subcommands, response fields, gate types, or behavior that neither skill mentions? New surface that agents will encounter belongs in the relevant skill.

If either question surfaces gaps, update the skill in the same PR. A separate skill-update PR is acceptable only when the scope is large enough to warrant it -- document the gap in the PR description so it isn't lost.

Source areas most likely to require skill updates:

| Area | Relevant skill |
|------|---------------|
| `src/cli/` -- subcommands, flags, JSON output types | all three |
| `src/engine/` -- advance loop, action values, response schema | koto-user, koto-adhoc |
| `src/gate.rs` -- gate types, structured output fields | all three |
| `src/template/` -- frontmatter fields, compiler errors/warnings | koto-author, koto-adhoc |

### Running skill evals

Run evals after modifying any skill content (`SKILL.md`, reference files, or evals themselves):

```bash
# Run evals for one skill
scripts/run-evals.sh koto-user

# Run only the named evals of a skill
scripts/run-evals.sh koto-user session-init-first-cycle hierarchy-temporal-blocking

# Run evals for all skills
scripts/run-evals.sh --all

# List skills with evals
scripts/run-evals.sh --list

# Re-validate latest results without re-running
scripts/run-evals.sh --validate koto-user
```

The script spawns a single `claude -p` session per skill that runs with-skill and without-skill agents for each eval, then grades against assertions.

An eval is chosen by its name in `evals.json`, or `eval-<id>` when it has none; a name the skill doesn't have is refused before a session starts. The iteration directory keeps the chosen list, and `--validate` checks against that list.

At most four agents work at once; `EVAL_MAX_AGENTS=<n>` sets another limit, a whole number of 1 or more in plain digits 0-9. The script sets it as `CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS`, past which Claude Code refuses to start another agent, and tells the session the number too. The limit isn't enforced everywhere: Claude Code before 2.1.217 doesn't know the variable, so there the session is only asked; of the settings files, only settings managed for the whole machine can set another value; forks and resumed agents count but are never refused; and a `claude` that a shell command starts isn't counted.

`EVAL_EXTRA_INSTRUCTIONS=<file>` names a text file with extra instructions for every agent of the run, such as which folders to stay in. The script puts the text into the session's prompt and asks the session to put it, word for word, at the top of every agent's prompt. That is a request, not a guarantee: the session writes those prompts, and nothing enforces or checks that the text is in them. The session is told to follow the text too. The script refuses to start a session when the variable is set but names no file, or the file is missing, unreadable or empty.

Before the session starts, the script prints a run header with the model, the commit, the folder, the chosen evals, the limit, whether extra instructions are used, and whether tracked files have uncommitted changes (untracked files aren't looked at). It's kept as `run_header.txt` in the iteration directory, and `--validate` prints it again when the iteration has one (one made with `--prep-only` doesn't).

When a session of the script runs plain `koto`, that koto uses a local throwaway store and none of the caller's koto credentials. The script passes the store's settings in the session's environment and in `--settings`, whose values win over those of the checkout's and the user's settings files. It empties the other names that choose a store, a decider or an authority, and `KOTO_WORKFLOWS_DIR`; other koto names, such as `KOTO_RETENTION_*`, `KOTO_REQUEST_STORE_*` and `KOTO_RUN_MODE`, still reach the evals' koto, but choose no store and carry no credential. First on the session's `PATH` is a small `koto` made for the run: it starts the real one only when the names that choose a store have the run's values and no decider or authority is set, refuses otherwise with the names of the wrong variables, and logs each call it gets in `koto_calls.log` in the iteration directory.

**None of that holds for evals prepared with `--prep-only`.** They run in your own Claude Code session, with no small `koto` and no throwaway store, so their koto uses your own store. `--validate` can't check their koto calls; it says so, and its exit code stays the same.

What the throwaway store doesn't cover in a run either: a koto called by its full path, or found after an agent or a shell's start file changed `PATH`, isn't seen or refused (the prompt asks agents not to do that, which is a request, not a barrier); settings managed for the whole machine win over the script's; that `--settings` wins over a checkout's settings file is taken as known, and if it didn't, the small `koto` would refuse, unless that file also sets `PATH`, since then it may not be found at all; and it's not known whether the values already apply when the session's start hooks run. koto still reads the caller's AWS key variables, which a local store doesn't use. An agent still runs as the caller and can reach their other logins, such as `gh`, git and ssh.

An eval that can't be done without running koto has `"calls_koto": true` in `evals.json`. Only a line `right` in the log counts as such a call. The plugin's hooks run `koto session anchor` and `koto wait touch` on their own, so those two are logged as `hook` and don't count, not even when an agent runs one itself. When a hook listed in `plugins/koto-skills/hooks/hooks.json` gains another koto call, add it to that list in `write_guard` in `scripts/run-evals.sh`, or it counts as an agent's. A koto call of a hook that somebody registered in their own settings, such as the plugin's unlisted `stop-workflows.sh`, still counts as an agent's. A call with no koto installed is logged as `no koto` and doesn't count either. The log belongs to the whole session, so with several evals it only shows that some call came through. After the session the script prints the names of the koto sessions and anchors in the temporary home and deletes the run's temporary folder. `EVAL_KEEP_SCRATCH=1` keeps the folder and prints its path, and a run that is killed leaves it behind too, so remove it yourself then.

Every chosen eval must come back graded. A run exits 2 when any of them has no grade, when an agent, with or without the skill, left no file with content in its `outputs/` directory, when a koto call was refused, or when no `right` koto call was logged although a chosen eval has `calls_koto`. A failed assertion beside any of these makes it exit 1, not 2; the output still lists missing grades and outputs, but of the koto calls it then shows only the counts. A suite with no evals is refused with exit 3, and so is a `TMPDIR` whose real path has a colon, since the run's own `koto` goes on `PATH` from there. `--all` names each skill that didn't pass under its cause and exits with the most severe one. The nested session runs from the repo root with `--permission-mode acceptEdits --allowedTools Bash` and a per-run scratch directory, whatever the host's default mode, and on the model `EVAL_MODEL` names (sonnet when unset), passed as `--model` and printed in the run header, never the host's default model; its transcript is kept as `runner_session.jsonl` in the iteration directory. A session that stopped in plan mode or had every command denied exits 4 with the mode in effect. The script refuses (exit 5) to start a session from a checkout under `~/.claude`, where Claude Code denies writes; run it from a checkout elsewhere. `scripts/run-evals_test.sh` tests the runner against a stub `claude`.

**Include eval results in the PR description** when submitting skill changes. Use this format:

```
## Eval Results

| Skill | Assertions | with_skill | without_skill | Delta |
|-------|-----------|------------|---------------|-------|
| koto-user | 18/18 (100%) | 100% | 60% | +40pp |
```

CI enforces that every skill has at least one eval (`check-evals-exist.sh`). Running the evals themselves is manual -- they require an Anthropic API key and spawn Claude sessions.
