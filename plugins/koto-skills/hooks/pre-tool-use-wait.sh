#!/usr/bin/env bash
# PreToolUse hook (every tool): end a declared wait when the session works.
#
# `koto wait set` run under KOTO_ANCHOR=anchor-<id> records the wait, points
# the harness session's root anchor at it, and creates the flag file
# `<koto home>/waits/<id>`: "a wait this harness session recorded may be in
# effect". A session that makes a tool call after that is working, not
# waiting, so this hook ends the wait with `koto wait touch`, which removes
# the flag and appends `wait_ended{activity}` when the pointed wait is still
# in effect and was recorded in this harness session.
#
# The hook runs on every tool call, so on the common path it starts one
# short process, the `cat` that reads the payload, and makes one file-system
# test. The payload comes through a socket, which bash can't open again as
# /dev/stdin on Linux; reading it with bash alone costs far more on a large
# payload, or needs a bash newer than macOS has. Nothing slow may come before
# that read, and the script sets no time limit of its own: a payload that
# never ends holds the call until the `timeout` in hooks.json stops the hook.
# Up to there it has written and ended nothing. It uses no other program than
# jq, for one question that is rarely asked (below), and koto. It:
#
#   1. reads `session_id` (the harness id) and `tool_name` from the payload
#      text, and gives up unless the id matches ^[A-Za-z0-9_-]{1,128}$. The
#      first `"session_id"` key in the payload is taken: the harness puts
#      the top-level one first;
#   2. on a shell call (`Bash`) whose first word is `koto`, after
#      `KOTO_*=value` assignments only, writes the stamp
#      `<koto home>/waits/<id>.hook` instead of testing the flag (never
#      through a symlink planted at that path). `koto wait
#      set` reads the stamp to record `activity_hook: seen`, since a wait is
#      recorded during such a call. When that koto call is not inert (below),
#      it goes on as with any other call;
#   3. on any other call, makes one `[ -e ]` test of the flag, and when the
#      flag is there and the call is not exempt, runs `koto wait touch`.
#
# Exempt from ending a wait (DESIGN-declared-waits.md, Decision 6):
#
#   - a call of a subagent: the session that started it may well be waiting
#     for that work, or for an answer beside it. The harness puts `agent_id`
#     at the top level of a subagent's payload and leaves it out of the
#     session's own (pre-tool-use-agent.sh goes by the same field). jq looks
#     for it, and only when the flag is there and the payload holds the text
#     `"agent_id"` at all. When jq is missing or can't read the payload, the
#     call counts as the session's own and ends the wait;
#   - a shell call that is a single inert koto command: its first word is
#     `koto` after `KOTO_*=value` assignments only; it holds none of `;`,
#     `&`, `|`, `<`, `>`, `(`, a backtick or a newline (so no `&&`, `||` or
#     `$(`), and no JSON escape but `\"`; and its verb is on the allowlist
#     below. `koto next` is not on it: it can run gates and actions.
#     `PATH=/tmp koto status x` and `KOTO_WAIT_KEEP=1 make` are not koto
#     calls at all, and end the wait like any other call;
#   - the harness's question tool, AskUserQuestion. Its name lives here and
#     nowhere in koto.
#
# `koto wait touch` runs in the foreground, before the call it answers: a
# koto call that records a new wait (`koto next` in a waiting state) must
# not have that wait ended by a touch still running behind it. It exits at
# once when there is no flag, and it removes the flag before anything can
# refuse it, a store mismatch included, so a broken store can't make every
# later call start koto. Its exit status is ignored.
#
# The hook always exits 0, prints nothing, and never blocks or changes the
# call.

trap 'exit 0' EXIT
# Nothing this hook does should print; closing stderr keeps a failed stamp
# write quiet without opening /dev/null, which would be a second file-system
# operation. koto gets its own /dev/null streams below.
exec 2>&-

# The harness question tool, exempt from ending a wait.
QUESTION_TOOL='AskUserQuestion'

# The patterns below name ASCII characters only. Bytes instead of characters
# keep them fast on a large payload.
LC_ALL=C

payload="$(cat)"

sid_re='[{,][[:space:]]*"session_id"[[:space:]]*:[[:space:]]*"([^"\\]*)"'
[[ $payload =~ $sid_re ]] || exit 0
id="${BASH_REMATCH[1]}"
[[ $id =~ ^[A-Za-z0-9_-]{1,128}$ ]] || exit 0

home="${KOTO_HOME:-}"
if [ -z "$home" ]; then
  [ -n "${HOME:-}" ] || exit 0
  home="$HOME/.koto"
fi
waits="$home/waits"

tool=""
tool_re='[{,][[:space:]]*"tool_name"[[:space:]]*:[[:space:]]*"([^"\\]*)"'
[[ $payload =~ $tool_re ]] && tool="${BASH_REMATCH[1]}"

# Whether a subagent makes this call (see the header).
from_subagent() {
  [[ $payload == *'"agent_id"'* ]] || return 1
  printf '%s' "$payload" |
    jq -e 'type == "object" and has("agent_id")' >/dev/null 2>/dev/null
}

touch_wait() {
  [ -e "$waits/$id" ] || return 0
  from_subagent && return 0
  koto wait touch --harness-session "$id" </dev/null >/dev/null 2>/dev/null
}

# raw: the shell command as it stands in the JSON text, escapes and all.
raw=""
is_shell=0
if [ "$tool" = "Bash" ]; then
  cmd_re='[{,][[:space:]]*"command"[[:space:]]*:[[:space:]]*"(([^"\\]|\\.)*)"'
  if [[ $payload =~ $cmd_re ]]; then
    raw="${BASH_REMATCH[1]}"
    is_shell=1
  fi
fi

# Whether `raw` starts a koto command: `koto` as the first word, after
# `KOTO_*=value` assignments only, whose values use characters that mean
# nothing to the shell. On a match, `rest` holds what follows `koto`.
rest=""
koto_call=0
if [ "$is_shell" -eq 1 ]; then
  assign='KOTO_[A-Za-z0-9_]*=[A-Za-z0-9_./:@%+,=-]*[[:space:]]+'
  koto_re="^[[:space:]]*(${assign})*koto([[:space:]]+(.*))?\$"
  if [[ $raw =~ $koto_re ]]; then
    koto_call=1
    rest="${BASH_REMATCH[3]}"
  fi
fi

# Whether the koto command is a single inert one (see the header).
inert() {
  local plain words
  # Any JSON escape but \" (a newline, a tab, a backslash, \u...) is out.
  plain="${rest//\\\"/}"
  [[ $plain == *\\* ]] && return 1
  case "$plain" in
    *[\;\&\|\<\>\(\`]*) return 1 ;;
  esac
  set -f
  # shellcheck disable=SC2206
  words=(${rest//\\\"/\"})
  set +f
  case "${words[0]:-}" in
    wait)
      case "${words[1]:-}" in set | show | clear | touch) return 0 ;; esac
      ;;
    status) return 0 ;;
    context)
      case "${words[1]:-}" in get | exists | list) return 0 ;; esac
      ;;
    decisions)
      case "${words[1]:-}" in
        list | show | chain | open | precedent | history | raised | attempts) return 0 ;;
      esac
      ;;
    session)
      case "${words[1]:-}" in
        dir | list | hierarchy | chain | identity | origin | reports | workflows | needed) return 0 ;;
      esac
      ;;
  esac
  return 1
}

if [ "$koto_call" -eq 1 ]; then
  stamp="$waits/$id.hook"
  # A symlink planted at the stamp's path is never written through: `: >`
  # would truncate, or create, whatever it points at. The stamp is then
  # left alone, and `koto wait set`, which reads it without following
  # links, records `activity_hook: unseen`.
  if [ ! -L "$stamp" ]; then
    # Create the waits directory the first time, so the stamp lands even
    # before any wait was recorded on this host.
    if ! : >"$stamp"; then
      mkdir -m 700 "$waits" </dev/null >/dev/null 2>/dev/null && : >"$stamp"
    fi
  fi
  inert || touch_wait
  exit 0
fi

[ "$tool" = "$QUESTION_TOOL" ] && exit 0
touch_wait
exit 0
