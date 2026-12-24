#!/usr/bin/env bash
# hook-smoke-test.sh - run the koto-skills plugin's hook checks
#
# The `hook-smoke-test` entry of scripts/ci/validate-plugins.list, which the
# `validate-plugins` job of .github/workflows/validate-plugins.yml runs after
# its one release build of koto. Five checks, in the order the workflow's
# steps had them: the Stop reminder with and without an active workflow, the
# session-start anchor hook, the session-start workflows hook, and the
# PreToolUse agent hook. Each runs in its own subshell, so one check's PATH
# and KOTO_SESSIONS_BASE don't reach the next, and the first failure ends the
# script, as a failed step ended the job.
#
# Copied into .claude/shirabe-extensions/work-on.md (the /work-on verification map), with any deliberate differences noted there; change both together.
#
# Usage: scripts/ci/hook-smoke-test.sh  (from the repository root, after
# `cargo build --release`; CARGO_TARGET_DIR is honoured)
# Exit code: 0 when all five pass; 1 at the first that fails, or when there is
# no koto binary to run them with.
set -euo pipefail

# The caller's koto settings win over a scratch HOME and could point koto at
# a real bucket. tests/script_koto_env.rs keeps this before the first koto run.
for name in KOTO_HOME $(compgen -v KOTO_SESSION_); do unset "$name"; done

release="${CARGO_TARGET_DIR:-target}/release"
if [ ! -x "$release/koto" ]; then
  echo "::error::no koto binary at $release/koto; run cargo build --release first"
  exit 1
fi
release="$(cd "$release" && pwd)"

# The Stop reminder checks run the hook, and so koto, with this script's HOME.
# The caller's own would bring in its ~/.koto/config.toml.
HOME="$(mktemp -d)"
export HOME

echo "--- Stop reminder with an active workflow"
(
  # Create a mock state file in a session directory.
  # koto discovers workflows by scanning session directories under KOTO_SESSIONS_BASE.
  SESSIONS_BASE=$(mktemp -d)
  SESSION_DIR="$SESSIONS_BASE/mock"
  mkdir -p "$SESSION_DIR"
  printf '{"schema_version":1,"workflow":"mock","template_hash":"abc123","created_at":"2025-01-01T00:00:00Z"}\n{"seq":1,"timestamp":"2025-01-01T00:00:00Z","type":"workflow_initialized","payload":{"template_path":"mock","variables":{}}}\n{"seq":2,"timestamp":"2025-01-01T00:00:00Z","type":"transitioned","payload":{"from":null,"to":"test-state","condition_type":"auto"}}\n' > "$SESSION_DIR/koto-mock.state.jsonl"

  # The Stop reminder is kept on disk, unregistered, as
  # plugins/koto-skills/hooks/stop-workflows.sh; run it directly.
  # It references 'koto' on PATH -- put our built binary on PATH.
  export PATH="$release:$PATH"
  export KOTO_SESSIONS_BASE="$SESSIONS_BASE"

  # Run the script and capture output.
  OUTPUT=$(bash plugins/koto-skills/hooks/stop-workflows.sh 2>/dev/null || true)
  if echo "$OUTPUT" | grep -q 'Active koto workflow detected'; then
    echo "PASS: Stop reminder script produced reminder with active workflow"
  else
    echo "::error::Stop reminder script did not produce expected reminder text"
    echo "Got: '$OUTPUT'"
    exit 1
  fi
)

echo "--- Stop reminder with no active workflow"
(
  # Use an empty sessions directory so no workflows are active.
  SESSIONS_BASE=$(mktemp -d)

  export PATH="$release:$PATH"
  export KOTO_SESSIONS_BASE="$SESSIONS_BASE"

  OUTPUT=$(bash plugins/koto-skills/hooks/stop-workflows.sh 2>/dev/null || true)
  if [ -z "$OUTPUT" ]; then
    echo "PASS: Stop reminder script is silent with no active workflows"
  else
    echo "::error::Stop reminder script produced unexpected output when no workflows are active"
    echo "Got: '$OUTPUT'"
    exit 1
  fi
)

echo "--- Session-start anchor hook"
(
  # The suite enforces the 300 ms bound on the hook's synchronous
  # part where CI is set, as it is on a runner.
  export PATH="$release:$PATH"
  bash plugins/koto-skills/hooks/test/session-start.test.sh
)

echo "--- Session-start workflows hook, with and without jq"
(
  # The suite runs every payload twice: with jq on the PATH, and with
  # a PATH of symlinks to only the commands the hook needs.
  bash plugins/koto-skills/hooks/test/session-start-workflows.test.sh
)

echo "--- PreToolUse agent hook"
(
  # The agent-hook part brings its own stub koto and runs the hook
  # under env -i, with no harness variables. The wait-hook part runs a
  # real koto, so it needs the build: KOTO_BIN points it at this one.
  KOTO_BIN="$release/koto" bash plugins/koto-skills/hooks/test/pre-tool-use-agent.test.sh
)

echo "All hook checks passed."
