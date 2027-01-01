# koto

Workflow orchestration engine for AI coding agents. koto enforces execution order through a state machine, persists progress atomically, and makes every state transition recoverable.

Agents call `koto next` to get their current directive and do the work. If something goes wrong, `koto rewind` rolls back to the previous state without losing the audit trail.

## Install

```bash
curl -fsSL https://raw.githubusercontent.com/tsukumogami/koto/main/install.sh | bash
```

The script detects your platform, downloads the latest release, verifies the checksum, and adds koto to your PATH. Set `KOTO_INSTALL_DIR` to change the install location (defaults to `~/.koto`).

Or via [tsuku](https://tsuku.dev): `tsuku install tsukumogami/koto`

The recipe lives in this repo at `.tsuku-recipes/koto.toml` and checks the download against the release's `checksums.txt`. The first install asks you to approve `tsukumogami/koto` as a recipe source.

Or download a binary directly from the [GitHub Releases page](https://github.com/tsukumogami/koto/releases).

Or build from source with Rust 1.88 or newer (the `rust-version` in `Cargo.toml`):

```bash
git clone https://github.com/tsukumogami/koto.git
cd koto
cargo build --release
# binary is at target/release/koto
```

## Quick start

### 1. Create a workflow template

Templates are markdown files with YAML front-matter. Each `##` heading defines a state, and `**Transitions**` lines define which states can follow.

```markdown
---
name: review
version: "1.0"
description: Code review workflow
variables:
  PR_URL: ""
---

## assess

Review the PR at {{PR_URL}} and summarize the changes.

**Transitions**: [feedback]

## feedback

Leave review comments on the PR.

**Transitions**: [done]

## done

Review complete.
```

States without transitions are terminal -- the workflow ends there.

### 2. Initialize a workflow

```bash
koto init review --template review.md
```

```json
{"name":"review","state":"assess"}
```

This creates a session directory at `~/.koto/sessions/review/` and writes a state file inside it. The state file starts with three lines: a header (schema version, workflow name, template hash, timestamp), a `workflow_initialized` event, and an initial `transitioned` event.

### 3. Get the current directive

```bash
koto next review
```

```json
{
  "action": "execute",
  "state": "assess",
  "directive": "Review the PR at {{PR_URL}} and summarize the changes.",
  "advanced": false,
  "expects": {
    "event_type": "evidence_submitted",
    "fields": {
      "summary": {"type": "string", "required": true}
    }
  },
  "error": null
}
```

The `action` field is `"execute"` while work remains and `"done"` at the terminal state. The `expects` object tells the agent what evidence to submit. The `advanced` flag is `true` when the call itself caused a state change (via `--with-data` or `--to`).

## Key concepts

**Templates** define the workflow: states, transitions between them, and directive text for each state. Variables (`{{KEY}}`) are interpolated into directives at runtime. The runtime also injects `{{SESSION_DIR}}`, which resolves to the session's absolute path so templates can reference session-local files. Use `koto template compile` to validate templates during development and see the compiled JSON output.

**Sessions** are stored at `~/.koto/sessions/<name>/`, keeping state files out of your working directory. Each session holds a state file and any artifacts the workflow produces. When a workflow reaches its terminal state, `koto next` automatically cleans up the session directory (pass `--no-cleanup` to keep it). Use `koto session dir <name>` to get the path, `koto session list` to see all sessions, or `koto session cleanup <name>` to remove one manually. `koto session pin <name> --reason <text>` keeps a finished session from every removal until `koto session unpin <name>`; a pinned session refuses cleanup, so unpin it first.

**Content ownership**: Agents submit workflow artifacts through `koto context add` rather than writing files directly. This gives koto full visibility into what was produced and enables content-aware gates (`context-exists`, `context-matches`) that check content state without shell commands. Use `koto context get` to retrieve content and `koto context list` to see what's been submitted.

**State files** (`koto-<name>.state.jsonl`) live inside session directories and use an event log format. The first line is a header with the schema version, workflow name, template hash, and creation timestamp. Subsequent lines are typed events with monotonic sequence numbers and type-specific payloads. The current state is derived by replaying the log -- specifically, the `to` field of the last state-changing event.

**Template integrity**: The template's SHA-256 hash is locked at init time and stored in the first event. If the compiled template changes, `next` will fail. To update the template, reinitialize the workflow.

**Cloud sync**: Sessions default to local storage, but koto can sync them to any S3-compatible backend (AWS S3, Cloudflare R2, MinIO). Configure your endpoint and credentials, and existing commands handle sync transparently. See the [cloud sync setup guide](docs/guides/cloud-sync-setup.md) for step-by-step instructions.

**Batch child spawning**: A coordinator template can fan out a dynamic task list to child workflows with declared dependencies (`waits_on`), wait for them via a `children-complete` gate, and route on aggregate outcomes. Submit the task list with `koto next <coord> --with-data @tasks.json`; the scheduler spawns one child per task, honors DAG ordering, and surfaces per-child progress under `scheduler.materialized_children`. The `koto-author` and `koto-user` skills each ship a batch-specific reference.

**Live dashboard**: `koto dashboard` opens a live TUI showing all sessions for the current repo as a tree with state, elapsed time, and task counts. Navigate with j/k, press Enter to open a detail panel, and q to quit. Pass `--once` to print a tab-separated snapshot and exit — useful for scripting or CI status checks.

**Configuration**: koto merges config from two layers: project config (`.koto/config.toml`, shared via version control) and user config (`~/.koto/config.toml`, machine-specific). `koto config set` writes to project config by default (like `git config`); use `--user` for machine-specific settings. Credentials are restricted to user config and environment variables -- they can't be set in project config. Use `koto config list` to see the resolved values.

## Agent integration

### Plugin installation (Claude Code)

The **koto-skills** plugin gives Claude Code agents the skills they need to author and run koto workflows. Add this to your project's `.claude/settings.json`:

```json
{
  "enabledPlugins": {
    "koto-skills@koto": true
  },
  "extraKnownMarketplaces": {
    "koto": {
      "source": {
        "source": "github",
        "repo": "tsukumogami/koto"
      },
      "sparsePaths": [".claude-plugin", "plugins/koto-skills"]
    }
  }
}
```

The `sparsePaths` entry keeps the checkout small -- Claude Code only fetches the plugin files, not the full koto repository.

### What the plugin provides

The plugin includes three skills:

- **koto-adhoc** -- Decompose a multi-phase task into a state-machine workflow and run it immediately, with no template file to author or commit. Reach for it the moment you are handed work with ordered phases or a decision partway through and are about to start step one by hand.
- **koto-author** -- Build a skill whose workflow is enforced by a state machine instead of by prose the agent has to remember to follow. Reach for it instead of hand-writing the SKILL.md yourself whenever a skill, command, or repeatable procedure has ordered phases, branching, or a checkpoint.
- **koto-user** -- Drive a workflow session koto is running, and get it unstuck when it stalls: a directive you cannot confidently act on, a blocking condition, a run that keeps returning the same state, a workflow to resume, or a step to undo.

### Workflow cycle

Once a skill is installed, the agent follows a simple cycle:

1. `koto init` -- start the workflow from a template
2. `koto next` -- get the current directive and `expects` schema
3. Execute the work described in the directive
4. `koto next --with-data @<file>` -- submit evidence matching the schema, written to a file first, or `koto next --to <state>` for a directed transition
5. Repeat from step 2 until `action` is `"done"`

The plugin registers no hooks. To pick up a workflow in a new session, run `koto workflows` to list active sessions and `koto next <name>` to resume one.

### For other AI agents

The `CLAUDE.md` at the repository root provides orientation for any AI agent working in the koto codebase, including build commands, project structure, and conventions.

Skills use the [Agent Skills](https://agentskills.io) open standard, which means they work across Claude Code, Codex, Cursor, Windsurf, and other platforms that support it. For project-specific workflows, write a SKILL.md alongside your template in `.claude/skills/<name>/` and commit both to version control.

## Documentation

- [CLI usage guide](docs/guides/cli-usage.md) -- all subcommands with examples, including template authoring tools
- [Cloud sync setup](docs/guides/cloud-sync-setup.md) -- configure S3-compatible cloud storage for cross-machine sessions
- [`default_action` authoring](docs/guides/default-action-authoring.md) -- which commands a template state may run, and how to write the action
- [Host pools and background actions](docs/guides/host-pools.md) -- cap how many sessions on a machine run a heavy command at once, and run commands longer than a tick
- [Error code reference](docs/reference/error-codes.md) -- structured error codes and handling
- [Custom skill authoring](docs/guides/custom-skill-authoring.md) -- creating workflow skills for AI agents

## License

See [LICENSE](LICENSE).
