#!/usr/bin/env bash
# SessionStart hook: open this agent session's koto anchor.
#
# Every agent session with the koto-skills plugin gets one anchor,
# `anchor-<session id>`, that keeps the koto sessions it starts, dispatches
# or reads from being removed while the agent session lives. The hook runs on
# startup, resume, compact and /clear, and:
#
#   1. reads `session_id`, `source`, `transcript_path` and `cwd` from the
#      payload with jq, and gives up unless the id is a plain name;
#   2. computes the agent process's token, `<host>:<pid>:<epoch-start>`, by
#      walking up from its parent past shells, so koto can link a /clear to
#      the anchor the same process ran before;
#   3. keeps the dispatcher it inherited (`KOTO_DISPATCHER_ANCHOR`, else
#      `KOTO_ANCHOR`), whatever it holds, cut to 256 bytes, and, only when no
#      `KOTO_ANCHOR` was inherited, niwa's reap key (`NIWA_REAP_KEY`): a
#      process launched from another agent session's shell carries that
#      session's `KOTO_ANCHOR`, and its parent's key must not mark it;
#   4. runs `koto session anchor open` with those and `--record-authority`
#      against the store the agent session's shells use: the one the
#      `KOTO_SESSION_*` configuration names, or koto's config files when
#      none is set (see koto_clean). The watchers of step 6 inherit the same
#      environment, so they write to the store the open used. koto decides
#      whether the dispatcher names an anchor and records the anchor's
#      origin either way. The open records the authority
#      the start was handed in `KOTO_AUTHORITY` in the anchor, or clears an
#      earlier start's; the variable stays in that one call's environment,
#      never on a command line. A koto from before the flag refuses it, and
#      the open runs again without it, recording nothing. The open also
#      records the program that wakes this agent session when a wait it
#      declared has a met item (`KOTO_WAKE_WATCHER`) and the file that says
#      the program is on (`KOTO_WAKE_WATCHER_ON`), or clears an earlier
#      start's. A koto from before those flags refuses them, and the open
#      runs again without them; a value koto calls malformed records neither
#      and adds `wake_watcher=invalid` to the log's result line. A koto from
#      before the origin record refuses a dispatcher that isn't an anchor
#      name, and the open runs again without the dispatcher;
#   5. replaces its block of `CLAUDE_ENV_FILE`, which Claude Code sources
#      before every shell command, when that file can be written safely:
#      `export KOTO_ANCHOR` and `export KOTO_DISPATCHER_ANCHOR`, both naming
#      its own anchor, and `export KOTO_DISPATCHER_PREFIX` naming its own
#      workspace prefix, the `prefix=` line the open printed (koto prints
#      one under the cloud backend; the hook takes it only as 16 lowercase
#      hex digits). A worker launched from these shells so records this
#      anchor's name with this anchor's prefix. With no valid prefix
#      printed (the local backend, or an open cut off or failed) the line is
#      `unset KOTO_DISPATCHER_PREFIX`, so the prefix of the dispatcher this
#      session inherited is never paired with this anchor's name and the
#      worker falls back to its own workspace's prefix. The anchor is the
#      one the open printed or, when the open printed none because the
#      watchdog cut it off or it failed without a refusal, the family's
#      first name, `anchor-<session id>`, so a slow store doesn't erase the
#      dispatcher a worker launched from these shells records. Only a
#      refused open writes
#      `unset KOTO_ANCHOR KOTO_DISPATCHER_ANCHOR KOTO_DISPATCHER_PREFIX`, so
#      the shells never keep the dispatcher's anchor or prefix; then
#      `unset NIWA_REAP_KEY`, since the key is this hook's to record and must
#      not reach a child, `unset KOTO_AUTHORITY`, so no shell of the session
#      and no worker or `claude -p` it launches carries the start's
#      authority, `unset KOTO_WAKE_WATCHER` and `unset KOTO_WAKE_WATCHER_ON`,
#      since the program wakes this session and not what it launches, and
#      `:`, because each env file is one link of an `&&` chain and must end
#      with status 0. When the file can't be written safely it returns the
#      `KOTO_ANCHOR` export line as additionalContext instead, only for an
#      anchor the open printed; a failure writing it leaves the file as it
#      was;
#   6. detaches a watcher for an anchor the open printed, unless it
#      inherited a `KOTO_ANCHOR` or already has a key: on a startup or a
#      resume that opened a successor, with an env file directory to read,
#      one that waits for niwa's key; after a
#      /clear that found a predecessor with no marker yet, one that copies
#      the marker.
#
# Steps 1 to 5 are the synchronous part, bounded by
# `hooks/test/session-start.test.sh`. The hook always exits 0 and prints
# nothing on stderr: without koto or jq it does nothing.
#
# Time. Each koto call gets KOTO_LIMIT seconds before a watchdog kills it,
# and the synchronous part's calls together get HOOK_DEADLINE seconds: a
# call that would run past the deadline gets only what is left, and one
# with nothing left isn't run. So a slow store can hold a session's start
# for at most about HOOK_DEADLINE seconds, inside the 30 seconds hooks.json
# gives the hook. An anchor open on a cloud store under load takes about
# five seconds (koto#985), which the old five-second limit cut off.
#
# Outcome log. Every koto call the hook or its watchers make appends one
# line to `<koto root>/anchor-hook/<session id>.log`, where the koto root is
# KOTO_HOME, else `~/.koto`: the time, the start's source, the verb, its
# exit status, the milliseconds it took, the seconds it was allowed, whether
# the watchdog killed it (`watchdog=fired`) or the deadline left it no time
# (`watchdog=skipped`), and the first line of what koto printed on stderr.
# The synchronous part then appends a `result` line naming the anchor the
# open printed (`-` for none) and the one the shells were given. Once a log
# passes about 64 KiB it is moved whole to `<session id>.log.1`, replacing
# the one there, so a session keeps at most about 128 KiB. A start removes
# the logs untouched for more than LOG_DAYS whole days (`find -mtime +N`:
# 15 days or more at 14). The log is written
# only into a directory that isn't a symlink, and nothing fails when it
# can't be written.
#
# The watchers run this same script with a `--watch-key` or
# `--watch-inherit` argument. Both stop after WATCH_LIMIT seconds; the
# inherit watcher stops earlier, at the `inherit_until` koto gave it.

trap 'exit 0' EXIT
exec 2>/dev/null

NAME_RE='^[A-Za-z0-9_-]{1,128}$'
ANCHOR_RE='^anchor-[A-Za-z0-9_-]+(-s[0-9]+)?$'
PREFIX_RE='^[0-9a-f]{16}$'
BLOCK_BEGIN='# >>> koto-skills'
BLOCK_END='# <<< koto-skills'
WATCH_INTERVAL=2
WATCH_LIMIT=180
# Seconds one koto call may take before it is killed, so a koto that stalls
# can't hold up the session's start. An open on a cloud store under load
# takes about five seconds, so this leaves it room several times over.
KOTO_LIMIT=20
# Seconds the synchronous part's koto calls may take together, the open and
# its retries alike. It keeps the hook inside the 30-second timeout
# hooks.json sets, with room for the env file and the watchdog's last tick.
HOOK_DEADLINE=25
# The deadline in force, in bash's SECONDS: none for the watchers, which
# run detached and are bounded by WATCH_LIMIT instead.
deadline=""
# The outcome log, its error scratch file and the start's source, once
# known. The watchers get the log's path as an argument.
LOG=""
ERRF=""
LOG_SOURCE=""
LOG_MAX=65536
LOG_DAYS=14

# Milliseconds since the epoch: from EPOCHREALTIME where bash has it (5.0
# on), else from perl (the bash 3.2 macOS ships has neither EPOCHREALTIME
# nor a millisecond `date`), else whole seconds.
now_ms() {
  local t="${EPOCHREALTIME:-}"
  if [ -n "$t" ]; then
    t="${t/[.,]/}"
    printf '%s\n' "$((10#$t / 1000))"
  elif ! perl -MTime::HiRes=time -e 'printf "%d\n", time * 1000'; then
    printf '%s\n' "$(($(date +%s) * 1000))"
  fi
}

# log_line <text>: append one line to the outcome log, if there is one.
log_line() {
  [ -n "$LOG" ] || return 0
  [ ! -L "$LOG" ] || return 0
  local size
  if [ -f "$LOG" ]; then
    size="$(wc -c <"$LOG")"
    if [ "${size// /}" -gt "$LOG_MAX" ] 2>/dev/null; then
      mv -f "$LOG" "$LOG.1"
    fi
  fi
  printf '%s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$1" >>"$LOG"
}

# log_open <root> <session id>: point the log at <root>/anchor-hook/<id>.log,
# creating the directory private to the user, when <root> is an absolute
# path and nothing on the way is a symlink.
log_open() {
  local root="$1" dir
  case "$root" in /*) ;; *) return 0 ;; esac
  dir="$root/anchor-hook"
  [ ! -L "$root" ] && [ ! -L "$dir" ] || return 0
  (umask 077 && mkdir -p "$dir") || return 0
  [ -d "$dir" ] && [ ! -L "$dir" ] || return 0
  LOG="$dir/$2.log"
  ERRF="$dir/.err.$$"
  # Regular files only, never followed through a symlink.
  find "$dir" -maxdepth 1 -type f \( -name '*.log' -o -name '*.log.1' -o -name '.err.*' \) \
    -mtime +"$LOG_DAYS" -exec rm -f {} + 2>/dev/null || true
}

# Runs koto the way every call in this hook runs it, the open and the
# watchers alike: with no anchor variable, so nothing acts under an
# inherited anchor, and with no CLAUDE_CODE_SESSION_ID, so koto renders no
# /workflows entry for the anchor. The KOTO_SESSION_* variables stay: they
# are store configuration, the same the agent session's shells run koto
# with, so the anchor lands in the store the session's own koto sessions
# use (the one those variables name, or the one koto's config files name
# when none is set). The watchers are started from this process and inherit
# its whole environment, so they write to the store the open created the
# anchor in.
# The call is killed after KOTO_LIMIT seconds, or what is left before the
# deadline when that is less; its output is then whatever it printed, which
# for an open is no valid `anchor=` line. A call with no time left isn't run
# and returns 124. Each call appends its outcome to the log.
koto_clean() {
  local cmd dog status limit end started err="" watch=no flag=""
  limit="$KOTO_LIMIT"
  if [ -n "$deadline" ] && [ $((deadline - SECONDS)) -lt "$limit" ]; then
    limit=$((deadline - SECONDS))
  fi
  if [ "$limit" -le 0 ]; then
    log_line "source=$LOG_SOURCE call=$3 status=124 ms=0 limit=0 watchdog=skipped"
    return 124
  fi
  started="$(now_ms)"
  if [ -n "$ERRF" ]; then
    env -u KOTO_ANCHOR -u KOTO_DISPATCHER_ANCHOR -u CLAUDE_CODE_SESSION_ID \
      koto "$@" 2>"$ERRF" &
  else
    env -u KOTO_ANCHOR -u KOTO_DISPATCHER_ANCHOR -u CLAUDE_CODE_SESSION_ID \
      koto "$@" &
  fi
  cmd=$!
  # A watchdog in plain shell: macOS has no `timeout` command. It checks
  # every second against the clock, so it outlives a koto that finishes by
  # at most a second, and a loaded host's slow `sleep` doesn't stretch the
  # limit. Before it kills the call it leaves a flag file beside the log,
  # so the log can say the kill was the watchdog's.
  [ -n "$ERRF" ] && flag="$ERRF.dog" && rm -f "$flag"
  end=$((SECONDS + limit))
  (
    while [ "$SECONDS" -lt "$end" ]; do
      sleep 1
      kill -0 "$cmd" || exit 0
    done
    [ -z "$flag" ] || : >"$flag"
    kill "$cmd"
  ) </dev/null >/dev/null 2>&1 &
  dog=$!
  wait "$cmd"
  status=$?
  kill "$dog"
  if [ -n "$flag" ] && [ -f "$flag" ]; then
    watch=fired
    rm -f "$flag"
  fi
  if [ -n "$ERRF" ] && [ -f "$ERRF" ]; then
    IFS= read -r err <"$ERRF"
    rm -f "$ERRF"
    err="$(printf '%s' "$err" | LC_ALL=C tr -c '[:print:]' ' ' | cut -c1-300)"
  fi
  log_line "source=$LOG_SOURCE call=$3 status=$status ms=$(($(now_ms) - started)) limit=$limit watchdog=$watch${err:+ err=$err}"
  return "$status"
}

# Whether the process in the token is still running; true with no pid.
agent_alive() {
  [ -z "$1" ] || kill -0 "$1"
}

# --watch-key <anchor> <env dir> <pid> [log]: read, never source, the sibling env
# files for niwa's `export NIWA_REAP_KEY='<value>'` line and record the value
# as the anchor's observed marker.
watch_key() {
  local anchor="$1" dir="$2" pid="$3" waited=0 f line v out
  while [ "$waited" -lt "$WATCH_LIMIT" ]; do
    agent_alive "$pid" || return 0
    for f in "$dir"/sessionstart-hook-*.sh; do
      [ -f "$f" ] && [ ! -L "$f" ] || continue
      while IFS= read -r line || [ -n "$line" ]; do
        case "$line" in
          "export NIWA_REAP_KEY="*) ;;
          *) continue ;;
        esac
        v="${line#export NIWA_REAP_KEY=}"
        v="${v#\'}"
        v="${v%\'}"
        [[ "$v" =~ $NAME_RE ]] || continue
        out="$(koto_clean session anchor observe "--anchor=$anchor" "--key=$v")"
        case "$out" in
          *observed=yes*) return 0 ;;
        esac
      done <"$f"
    done
    sleep "$WATCH_INTERVAL"
    waited=$((waited + WATCH_INTERVAL))
  done
}

# Seconds since the epoch for an RFC 3339 UTC time, or nothing.
epoch_of() {
  local t="${1%%.*}"
  t="${t%Z}"
  date -u -j -f '%Y-%m-%dT%H:%M:%S' "$t" +%s || date -u -d "${t}Z" +%s
}

# --watch-inherit <anchor> <inherit_until> <pid> [log]: copy the /clear
# predecessor's marker once it has one, until inherit_until and never longer
# than the watch limit.
watch_inherit() {
  local anchor="$1" until_s now limit out
  local pid="$3"
  now="$(date +%s)"
  limit=$((now + WATCH_LIMIT))
  until_s="$(epoch_of "$2")"
  if [ -n "$until_s" ] && [ "$until_s" -lt "$limit" ]; then
    limit="$until_s"
  fi
  while [ "$(date +%s)" -lt "$limit" ]; do
    agent_alive "$pid" || return 0
    out="$(koto_clean session anchor observe "--anchor=$anchor" --inherit)"
    case "$out" in
      *observed=yes*) return 0 ;;
    esac
    sleep "$WATCH_INTERVAL"
  done
}

# watch_log <path>: log the watcher's calls to the file the start hook
# named, when it is one the start hook could have named.
watch_log() {
  case "$1" in
    /*/anchor-hook/*.log) ;;
    *) return 0 ;;
  esac
  [ -d "${1%/*}" ] && [ ! -L "${1%/*}" ] || return 0
  LOG="$1"
  ERRF="${1%/*}/.err.$$"
  LOG_SOURCE=watch
}

case "${1:-}" in
  --watch-key)
    watch_log "${5:-}"
    watch_key "$2" "$3" "$4"
    exit 0
    ;;
  --watch-inherit)
    watch_log "${5:-}"
    watch_inherit "$2" "$3" "$4"
    exit 0
    ;;
esac

# The synchronous part's deadline runs from here.
deadline=$((SECONDS + HOOK_DEADLINE))

command -v koto >/dev/null || exit 0
command -v jq >/dev/null || exit 0

payload="$(cat)"
{
  IFS= read -r -d '' session_id
  IFS= read -r -d '' start_source
  IFS= read -r -d '' transcript_path
  IFS= read -r -d '' payload_cwd
} < <(printf '%s' "$payload" | jq -j '
  (.session_id, .source, .transcript_path, .cwd)
  | (if type == "string" then . else "" end) + "\u0000"')

[[ "$session_id" =~ $NAME_RE ]] || exit 0
case "$start_source" in
  startup | resume | compact | clear) ;;
  *) start_source=other ;;
esac
LOG_SOURCE="$start_source"
if [ -n "${KOTO_HOME:-}" ]; then
  log_open "$KOTO_HOME" "$session_id"
elif [ -n "${HOME:-}" ]; then
  log_open "$HOME/.koto" "$session_id"
fi

# Prints "<ppid> <epoch-start> <command name>" for a pid.
proc_info() {
  local pid="$1" stat rest btime hz line ppid lstart start
  if [ -r "/proc/$pid/stat" ]; then
    read -r stat <"/proc/$pid/stat" || return 1
    local comm="${stat#*(}"
    comm="${comm%)*}"
    rest="${stat##*) }"
    # shellcheck disable=SC2086
    set -- $rest
    # After the command name, field 4 (ppid) is $2 and field 22 (the start
    # time in clock ticks since boot) is ${20}.
    btime="$(sed -n 's/^btime //p' /proc/stat)"
    hz="$(getconf CLK_TCK)"
    [ -n "$btime" ] && [ -n "$hz" ] || return 1
    printf '%s %s %s\n' "$2" "$((btime + ${20} / hz))" "$comm"
    return 0
  fi
  line="$(LC_ALL=C ps -o ppid=,lstart=,comm= -p "$pid")" || return 1
  # shellcheck disable=SC2086
  set -- $line
  [ "$#" -ge 7 ] || return 1
  ppid="$1"
  lstart="$2 $3 $4 $5 $6"
  shift 6
  start="$(LC_ALL=C date -j -f '%a %b %d %T %Y' "$lstart" +%s)" ||
    start="$(LC_ALL=C date -d "$lstart" +%s)" || return 1
  printf '%s %s %s\n' "$ppid" "$start" "$*"
}

# The agent process: the first ancestor that isn't a shell.
agent_pid=""
token=""
pid="$PPID"
for _ in 1 2 3 4 5 6 7 8; do
  info="$(proc_info "$pid")" || break
  ppid="${info%% *}"
  rest="${info#* }"
  start="${rest%% *}"
  comm="${rest#* }"
  comm="${comm##*/}"
  comm="${comm#-}"
  case "$comm" in
    sh | bash | zsh | dash | ksh | mksh | fish | tcsh | csh)
      [ -n "$ppid" ] && [ "$ppid" -gt 1 ] || break
      pid="$ppid"
      continue
      ;;
  esac
  agent_pid="$pid"
  token="${HOSTNAME:-$(uname -n)}:$pid:$start"
  break
done

# The anchor family's first name, which the shells get when the open prints
# no anchor of its own (see step 5). The id passed the plain-name check, so
# the name holds only plain-name characters and is safe inside the env
# file's single quotes.
derived="anchor-$session_id"

# cut_bytes <value> <n>: sets CUT to the value's first n bytes, less the
# bytes of a UTF-8 character the cut would split. koto's argument parser
# refuses invalid UTF-8 before the open runs, so a cut mid-character would
# fail the open. The work is byte by byte, under an LC_ALL=C local to the
# function, and the result is set, not printed, so no trailing newline of
# the value is lost to a command substitution.
cut_bytes() {
  local LC_ALL=C
  local v="$1" n="$2" i k need=0
  if [ "${#v}" -gt "$n" ]; then
    v="${v:0:n}"
    # Back from the end over continuation bytes to the last character's
    # lead byte, which says how many continuation bytes it needs.
    i=$((${#v} - 1))
    k=0
    while [ "$i" -gt 0 ] && [[ "${v:i:1}" == [$'\x80'-$'\xbf'] ]]; do
      i=$((i - 1))
      k=$((k + 1))
    done
    if [[ "${v:i:1}" == [$'\xc0'-$'\xdf'] ]]; then
      need=1
    elif [[ "${v:i:1}" == [$'\xe0'-$'\xef'] ]]; then
      need=2
    elif [[ "${v:i:1}" == [$'\xf0'-$'\xf7'] ]]; then
      need=3
    fi
    [ "$k" -lt "$need" ] && v="${v:0:i}"
  fi
  CUT="$v"
}

# The dispatcher goes to the open whatever it holds: koto, not the hook,
# decides whether it names an anchor, and records one that doesn't as an
# unrecorded origin. The cut is to 256 bytes, koto's bound on the value,
# so an oversized environment value never reaches the command line whole.
cut_bytes "${KOTO_DISPATCHER_ANCHOR:-${KOTO_ANCHOR:-}}" 256
dispatcher="$CUT"
inherited_anchor="${KOTO_ANCHOR:-}"
key=""
if [ -z "$inherited_anchor" ]; then
  key="${NIWA_REAP_KEY:-}"
  [[ "$key" =~ $NAME_RE ]] || key=""
fi

# Every value goes in `--flag=value` form, so one that starts with `-` is
# never read as a flag.
args=(session anchor open "--harness-session=$session_id" "--source=$start_source")
[ -n "$token" ] && args+=("--process=$token")
[ -n "$key" ] && args+=("--observed-key=$key")
[ -n "$transcript_path" ] && args+=("--transcript-path=$transcript_path")
[ -n "$payload_cwd" ] && [ -d "$payload_cwd" ] && args+=("--workspace=$payload_cwd")

# Whether the last open was refused: exit 2 with no anchor= line. A call
# cut off by the watchdog exits otherwise, so it is never taken for one.
# It reads the globals `out` and `status` that open_anchor sets; nothing
# else assigns them, so the `exported` decision below can ask again.
open_refused() {
  [ "$status" -eq 2 ] || return 1
  case "$out" in
    anchor=* | *$'\n'anchor=*) return 1 ;;
  esac
  return 0
}

# The program that wakes this agent session once a wait it declared has a
# met item, and the file that says the program is on. koto judges both. Each
# is cut a little past the longest value koto takes, so an oversized one
# never reaches the command line whole and is still refused as too long. A
# variable that isn't set adds no flag: --record-authority alone tells koto
# to clear what an earlier start recorded.
wake_args=()
cut_bytes "${KOTO_WAKE_WATCHER:-}" 1028
[ -n "$CUT" ] && wake_args+=("--wake-watcher=$CUT")
cut_bytes "${KOTO_WAKE_WATCHER_ON:-}" 1028
[ -n "$CUT" ] && wake_args+=("--wake-watcher-on=$CUT")

# open_anchor <arg...>: runs the open with the wake program's flags and
# --record-authority. A koto from before a flag refuses the whole open, so a
# refused one runs again without the wake program's, and then without
# --record-authority: such a koto still opens the anchor, recording what it
# knows how to. Sets out and status.
open_anchor() {
  if [ "${#wake_args[@]}" -gt 0 ]; then
    out="$(koto_clean "$@" "${wake_args[@]}" --record-authority)"
    status=$?
    open_refused || return 0
  fi
  out="$(koto_clean "$@" --record-authority)"
  status=$?
  if open_refused; then
    out="$(koto_clean "$@")"
    status=$?
  fi
}

if [ -n "$dispatcher" ]; then
  open_anchor "${args[@]}" "--dispatched-by=$dispatcher"
  # A koto from before the origin record refuses the whole open over a
  # dispatcher that isn't an anchor name: open again without it. A refusal
  # with an anchor name is koto's answer to something else and stands.
  if open_refused && ! [[ "$dispatcher" =~ $ANCHOR_RE ]]; then
    open_anchor "${args[@]}"
  fi
else
  open_anchor "${args[@]}"
fi

anchor=""
opened=""
observed=""
previous=""
inherit_until=""
prefix=""
wake_note=""
while IFS= read -r line; do
  case "$line" in
    anchor=*) anchor="${line#anchor=}" ;;
    opened=*) opened="${line#opened=}" ;;
    observed=*) observed="${line#observed=}" ;;
    previous=*) previous="${line#previous=}" ;;
    inherit_until=*) inherit_until="${line#inherit_until=}" ;;
    prefix=*) prefix="${line#prefix=}" ;;
    wake_watcher=invalid) wake_note=" wake_watcher=invalid" ;;
  esac
done <<<"$out"
[[ "$anchor" =~ $ANCHOR_RE ]] || anchor=""
# The anchor's own workspace prefix, taken only beside an anchor the open
# printed and only in the shape koto writes, so it is safe inside the env
# file's single quotes.
[ -n "$anchor" ] && [[ "$prefix" =~ $PREFIX_RE ]] || prefix=""

# Two names, kept apart. `anchor` is the one the open printed, and only it
# is acted on: the watchers and the additionalContext fallback read it, so
# nothing runs against an anchor the open didn't confirm. `exported` is the
# one the shells get: the printed anchor, else the derived name when the
# watchdog cut the open off or it failed without a refusal, so a dispatcher
# behind a slow store still has a name for its workers to record. A refused
# open, such as a session id koto won't name an anchor after, exports
# nothing.
if [ -n "$anchor" ]; then
  exported="$anchor"
elif open_refused; then
  exported=""
else
  exported="$derived"
fi
log_line "source=$start_source result anchor=${anchor:--} exported=${exported:--} prefix=$([ -n "$prefix" ] && echo yes || echo no)$wake_note"

# The env file is written only when it is a regular file, or not there yet,
# in a directory of this session's own that isn't a symlink.
env_dir=""
if [ -n "${CLAUDE_ENV_FILE:-}" ]; then
  d="${CLAUDE_ENV_FILE%/*}"
  if [ "$d" != "$CLAUDE_ENV_FILE" ] && [ "${d##*/}" = "$session_id" ] &&
    [ -d "$d" ] && [ ! -L "$d" ] &&
    [ ! -L "$CLAUDE_ENV_FILE" ] &&
    { [ -f "$CLAUDE_ENV_FILE" ] || [ ! -e "$CLAUDE_ENV_FILE" ]; }; then
    env_dir="$d"
  fi
fi

if [ -n "$env_dir" ]; then
  tmp="$(mktemp "$env_dir/.koto-skills.XXXXXX")" || exit 0
  {
    if [ -f "$CLAUDE_ENV_FILE" ]; then
      inside=0
      while IFS= read -r line || [ -n "$line" ]; do
        if [ "$inside" -eq 0 ] && [ "$line" = "$BLOCK_BEGIN" ]; then
          inside=1
        elif [ "$inside" -eq 1 ]; then
          [ "$line" = "$BLOCK_END" ] && inside=0
        else
          printf '%s\n' "$line"
        fi
      done <"$CLAUDE_ENV_FILE"
    fi
    printf '%s\n' "$BLOCK_BEGIN"
    if [ -n "$exported" ]; then
      printf "export KOTO_ANCHOR='%s'\n" "$exported"
      printf "export KOTO_DISPATCHER_ANCHOR='%s'\n" "$exported"
      if [ -n "$prefix" ]; then
        printf "export KOTO_DISPATCHER_PREFIX='%s'\n" "$prefix"
      else
        printf 'unset KOTO_DISPATCHER_PREFIX\n'
      fi
    else
      printf 'unset KOTO_ANCHOR KOTO_DISPATCHER_ANCHOR KOTO_DISPATCHER_PREFIX\n'
    fi
    printf 'unset NIWA_REAP_KEY\n'
    printf 'unset KOTO_AUTHORITY\n'
    printf 'unset KOTO_WAKE_WATCHER\n'
    printf 'unset KOTO_WAKE_WATCHER_ON\n'
    printf ':\n'
    printf '%s\n' "$BLOCK_END"
  } >"$tmp" || {
    rm -f "$tmp"
    exit 0
  }
  mv -f "$tmp" "$CLAUDE_ENV_FILE" || rm -f "$tmp"
elif [ -n "$anchor" ]; then
  jq -n --arg ctx "export KOTO_ANCHOR='$anchor'" '{
    hookSpecificOutput: {hookEventName: "SessionStart", additionalContext: $ctx}
  }'
fi

[ -n "$anchor" ] || exit 0

# Starts this script again as a watcher in a session of its own, with every
# descriptor redirected, so the hook returns without waiting for it.
detach() {
  if command -v setsid >/dev/null; then
    setsid bash "${BASH_SOURCE[0]}" "$@" "$LOG" </dev/null >/dev/null 2>&1 &
  else
    nohup bash "${BASH_SOURCE[0]}" "$@" "$LOG" </dev/null >/dev/null 2>&1 &
  fi
}

if [ -z "$inherited_anchor" ] && [ -z "$key" ] && [ -n "$env_dir" ]; then
  if [ "$start_source" = startup ] || { [ "$start_source" = resume ] && [ "$opened" = successor ]; }; then
    detach --watch-key "$anchor" "$env_dir" "$agent_pid"
  fi
fi
if [ "$start_source" = clear ] && [ "$observed" = no ] && [ -n "$previous" ]; then
  detach --watch-inherit "$anchor" "$inherit_until" "$agent_pid"
fi

exit 0
