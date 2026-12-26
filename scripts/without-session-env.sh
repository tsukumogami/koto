#!/usr/bin/env bash
# Runs a command with none of koto's session, anchor or authority variables
# in its environment: KOTO_SESSIONS_BASE, every KOTO_SESSION_* variable,
# KOTO_ANCHOR, KOTO_DISPATCHER_ANCHOR, KOTO_DISPATCHER_PREFIX and
# KOTO_AUTHORITY. It also removes the calling session's identity and settings:
# CLAUDE_CODE_SESSION_ID, KOTO_WORKFLOWS_DIR, KOTO_TICK_SESSION,
# KOTO_WORKFLOWS_HOST_SESSION and the decider's KOTO_DECIDER,
# KOTO_DECIDER_API_KEY, KOTO_DECIDER_ENDPOINT and KOTO_CLASSIFIER_STABILITY.
# That is the environment hosted CI gives a suite.
#
# Every command in .claude/shirabe-extensions/verification-map.json runs
# through this script, and so does the session scripts/run-evals.sh starts.
# The koto driving a /work-on run sets KOTO_SESSIONS_BASE on every command
# its gate starts, and passes on the KOTO_SESSION_* values that chose its
# backend, so a suite started there would otherwise run against that run's
# store. A session started through a workspace manager can also export the
# anchor variables, and a test that inherits them reads the caller's anchor
# instead of its own fixture.
#
# Claude Code sets CLAUDE_CODE_SESSION_ID in every process it starts, and
# koto reads it as the run's driver and to decide whose answer a record is.
# A test that means to set its own fixture id and forgets would otherwise get
# the caller's and pass for the wrong reason. A SessionStart hook can set
# KOTO_WORKFLOWS_DIR, where koto's /workflows renderer writes. koto sets
# KOTO_TICK_SESSION on the commands a gate starts, and `koto workflows
# publish` falls back to KOTO_WORKFLOWS_HOST_SESSION. The decider names are
# removed together: a key turns the decider on, and the two settings say how far
# it may go.
#
# Only CLAUDE_CODE_SESSION_ID is removed among the CLAUDE_* names: it is the
# only one koto reads, and others, such as CLAUDE_PLUGIN_ROOT, may be what a
# map command needs. tests/verification_map_env.rs sets every name in
# HOST_SESSION_ENV (tests/support/host_session.rs), the host variables koto's
# library reads, so adding one there fails that test until it is added here.
#
#   without-session-env.sh <command> [<arg>...]
#       removes the variables, then runs --check on the result.
#   without-session-env.sh --check <command> [<arg>...]
#       exits 1 naming each such variable that is set, without starting
#       <command>; runs <command> when none is.
#
# Names are read from the environment itself (env -0), not from the shell's
# variables, so a name the shell can't hold is still found and removed.
set -euo pipefail

usage() {
  echo "usage: without-session-env.sh [--check] <command> [<arg>...]" >&2
  exit 64
}

# Lists the names. The listing goes through a file so a failed env -0 stops
# the script instead of reading as an empty environment: under --check the
# failure exits non-zero and the command never starts.
session_names() {
  local listing entry
  listing=$(mktemp)
  if ! env -0 >"$listing"; then
    rm -f "$listing"
    echo "without-session-env: can't list the environment with env -0" >&2
    exit 70
  fi
  while IFS= read -r -d '' entry; do
    case "${entry%%=*}" in
      KOTO_SESSIONS_BASE | KOTO_SESSION_* | KOTO_ANCHOR | KOTO_DISPATCHER_ANCHOR | \
        KOTO_DISPATCHER_PREFIX | KOTO_AUTHORITY | \
        CLAUDE_CODE_SESSION_ID | KOTO_WORKFLOWS_DIR | KOTO_TICK_SESSION | KOTO_WORKFLOWS_HOST_SESSION | \
        KOTO_DECIDER | KOTO_DECIDER_API_KEY | KOTO_DECIDER_ENDPOINT | \
        KOTO_CLASSIFIER_STABILITY)
        printf '%s\n' "${entry%%=*}"
        ;;
    esac
  done <"$listing"
  rm -f "$listing"
}

if [ "${1:-}" = "--check" ]; then
  shift
  [ "$#" -gt 0 ] || usage
  left=$(session_names)
  if [ -n "$left" ]; then
    while IFS= read -r name; do
      echo "without-session-env: $name is set; not running $1" >&2
    done <<<"$left"
    exit 1
  fi
  exec "$@"
fi

[ "$#" -gt 0 ] || usage
unset_args=()
while IFS= read -r name; do
  unset_args+=(-u "$name")
done < <(session_names)
exec env ${unset_args[@]+"${unset_args[@]}"} "$BASH" "$0" --check "$@"
