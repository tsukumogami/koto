#!/usr/bin/env bash
# Tests for hooks/session-start.sh, on synthetic SessionStart payloads.
#
#   session-start.test.sh [test-name ...]
#
# koto must be on the PATH (CI puts target/release first). Each test runs in
# a temp directory of its own, with its own KOTO_SESSIONS_BASE, HOME and
# `session-env` tree, and with no niwa variable, so the whole suite is also
# the no-niwa case.
#
# The hook runs under a stand-in agent process: a perl process that runs the
# hook once per line it reads, the way Claude Code runs it once per start.
# The hook walks up to that process for its token, so starts it runs share a
# token, and its watchers exit once it does.
#
# The timing test enforces the 300 ms bound on the hook's synchronous part
# when CI is set (GitHub Actions sets it) or KOTO_HOOK_TIMING=enforce, and
# only reports it otherwise: a loaded workstation says little about the
# hook.
#
# shellcheck disable=SC1090,SC2016
# (env files are sourced by path, and many checks pass shell or jq text to
# `sh -c` in single quotes on purpose.)

set -u

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
HOOK="$HERE/../session-start.sh"
export HOOK

for v in $(compgen -v KOTO_SESSION_) $(compgen -v NIWA_) $(compgen -v CLAUDE_); do
  unset "$v"
done
unset KOTO_ANCHOR KOTO_DISPATCHER_ANCHOR KOTO_DISPATCHER_PREFIX KOTO_WORKFLOWS_DIR XDG_CONFIG_HOME
unset KOTO_WAKE_WATCHER KOTO_WAKE_WATCHER_ON
unset KOTO_RETENTION_KEEP KOTO_RETENTION_IDLE_PERIOD KOTO_RETENTION_STALE_AFTER

if ! command -v koto >/dev/null; then
  echo "session-start.test.sh: koto is not on the PATH" >&2
  exit 2
fi

# The stand-in agent process. Each line on stdin is `<payload>\t<env file>`
# (`-` for no CLAUDE_ENV_FILE); it runs the hook with that payload on stdin
# and writes the hook's stdout, stderr, exit code and wall time in
# milliseconds beside the payload.
AGENT_PL='
use Time::HiRes qw(time);
while (my $line = <STDIN>) {
  chomp $line;
  my ($payload, $envfile) = split /\t/, $line;
  if ($envfile eq "-") { delete $ENV{CLAUDE_ENV_FILE} } else { $ENV{CLAUDE_ENV_FILE} = $envfile }
  my $t0 = time;
  my $pid = fork();
  if ($pid == 0) {
    open(STDIN, "<", $payload) or exit 1;
    open(STDOUT, ">", "$payload.out") or exit 1;
    open(STDERR, ">", "$payload.err") or exit 1;
    exec("bash", $ENV{HOOK}) or exit 1;
  }
  waitpid($pid, 0);
  my $rc = $? >> 8;
  my $ms = int((time - $t0) * 1000);
  open(my $fh, ">", "$payload.ms"); print $fh "$ms\n"; close $fh;
  open($fh, ">", "$payload.rc.tmp"); print $fh "$rc\n"; close $fh;
  rename("$payload.rc.tmp", "$payload.rc");
}
'

GUARDED_CLOSE='[ -n "$NIWA_REAP_KEY" ] || exit 0; command -v koto >/dev/null 2>&1 || exit 0; koto session anchor close --help >/dev/null 2>&1 || exit 0; exec koto session anchor close --key="$NIWA_REAP_KEY" --harness-session="$NIWA_SESSION_ID"'

# `start` waits for `go`; `yes` reaches the terminal `done`.
TEMPLATE='---
name: hook-test
version: "1.0"
initial_state: start
states:
  start:
    accepts:
      go:
        type: enum
        required: true
        values: ["yes"]
    transitions:
      - target: done
        when:
          go: "yes"
  done:
    terminal: true
---

## start

Start.

## done

Done.
'

# `work` loops on `more` and ends on `stop`.
LOOP_TEMPLATE='---
name: hook-loop
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      go:
        type: enum
        required: true
        values: ["more", "stop"]
    transitions:
      - target: work
        when:
          go: "more"
      - target: done
        when:
          go: "stop"
  done:
    terminal: true
---

## work

Work.

## done

Done.
'

FAILED=0
CURRENT=""

fail() {
  echo "  FAIL [$CURRENT]: $*"
  FAILED=1
}

check() {
  local what="$1"
  shift
  if ! "$@"; then
    fail "$what"
  fi
}

# A fresh temp tree for one test, entered as the working directory.
setup() {
  T="$(mktemp -d)"
  T="$(cd "$T" && pwd -P)"
  mkdir -p "$T/base" "$T/home" "$T/cache" "$T/work" "$T/session-env" "$T/payloads"
  printf '%s' "$TEMPLATE" >"$T/hook-test.md"
  printf '%s' "$LOOP_TEMPLATE" >"$T/hook-loop.md"
  export KOTO_SESSIONS_BASE="$T/base" HOME="$T/home" XDG_CACHE_HOME="$T/cache"
  cd "$T/work" || exit 2
  AGENT_FD_OPEN=0
}

teardown() {
  agent_stop
  pkill -f "$T/" >/dev/null 2>&1 || true
  cd / || true
  if [ -n "${KOTO_HOOK_TEST_KEEP:-}" ]; then
    echo "  kept $T"
  else
    rm -rf "$T"
  fi
}

# payload <session id> <source> [transcript path] [cwd]: writes a payload
# file and prints its path.
payload() {
  local f
  f="$(mktemp "$T/payloads/p.XXXXXX")"
  jq -n --arg id "$1" --arg src "$2" --arg tp "${3:-}" --arg cwd "${4:-$T/work}" \
    '{session_id: $id, source: $src, hook_event_name: "SessionStart", cwd: $cwd}
     + (if $tp == "" then {} else {transcript_path: $tp} end)' >"$f"
  printf '%s\n' "$f"
}

# A raw payload from a JSON string.
raw_payload() {
  local f
  f="$(mktemp "$T/payloads/p.XXXXXX")"
  printf '%s' "$1" >"$f"
  printf '%s\n' "$f"
}

# envfile <session id>: the session's hook env file, created empty.
envfile() {
  mkdir -p "$T/session-env/$1"
  local f="$T/session-env/$1/sessionstart-hook-1.sh"
  [ -e "$f" ] || : >"$f"
  printf '%s\n' "$f"
}

# hook <payload> <env file|->: one start under a stand-in agent process of
# its own, which exits as soon as the hook does.
hook() {
  printf '%s\t%s\n' "$1" "$2" | perl -e "$AGENT_PL"
}

# agent_start [VAR=value ...]: a long-lived stand-in agent process, with
# those variables in its environment. Starts run through agent_hook share its
# token until agent_stop.
agent_start() {
  rm -f "$T/agent.fifo"
  mkfifo "$T/agent.fifo"
  env "$@" perl -e "$AGENT_PL" <"$T/agent.fifo" &
  AGENT_PID=$!
  exec 7>"$T/agent.fifo"
  AGENT_FD_OPEN=1
}

agent_hook() {
  printf '%s\t%s\n' "$1" "$2" >&7
  local i=0
  while [ ! -f "$1.rc" ] && [ "$i" -lt 600 ]; do
    sleep 0.1
    i=$((i + 1))
  done
}

agent_stop() {
  if [ "${AGENT_FD_OPEN:-0}" -eq 1 ]; then
    exec 7>&-
    wait "$AGENT_PID" 2>/dev/null
    AGENT_FD_OPEN=0
  fi
}

rc_of() { cat "$1.rc"; }

# The anchor an env file exports, or nothing.
anchor_in() {
  sed -n "s/^export KOTO_ANCHOR='\(.*\)'\$/\1/p" "$1"
}

# The koto-owned keys of a session.
keys() {
  koto context list "$1" --prefix koto/ | jq -r '.[]'
}

has_key() {
  keys "$1" | grep -qx -- "$2"
}

observed() {
  has_key "$1" koto/anchor/observed
}

anchors() {
  local d
  for d in "$T/base"/anchor-*; do
    [ -d "$d" ] && printf '%s\n' "${d##*/}"
  done
}

init() {
  # init <name> [extra args...], under whatever KOTO_ANCHOR the caller set.
  local name="$1"
  shift
  koto init "$name" --template "$T/hook-test.md" "$@" >/dev/null
}

tick_done() {
  koto next "$1" --with-data '{"go": "yes"}' >/dev/null
}

prune_json() {
  koto session prune "$@"
}

kept() {
  # kept <prune json> <name>
  printf '%s' "$1" | jq -e --arg n "$2" '.kept | map(.name) | index($n) != null' >/dev/null
}

removed() {
  printf '%s' "$1" | jq -e --arg n "$2" '.removed | map(if type == "string" then . else .name end) | index($n) != null' >/dev/null
}

kept_detail() {
  printf '%s' "$1" | jq -r --arg n "$2" '.kept[] | select(.name == $n) | (.detail // .reason // "")'
}

# Seconds from now until a hierarchy's retention passes.
until_passes() {
  koto session hierarchy "$1" --json |
    jq -r '.retention.passes_at | sub("\\.[0-9]+"; "") | fromdateiso8601 - now | ceil'
}

hash_dir() {
  find "$1" -type f ! -name context-reads.jsonl -print0 | sort -z |
    xargs -0 shasum -a 256 | shasum -a 256
}

# Whether a watcher for an anchor is running. pgrep runs in this shell, not
# under `sh -c`, so the pattern can't match the command that searches for it.
watchers_for() {
  pgrep -f "session-start.sh --watch-[a-z]* $1( |\$)" >/dev/null
}

no_watchers_for() {
  ! watchers_for "$1"
}

# ===== The env file block =====

test_block() {
  local e p before
  e="$(envfile S1)"
  printf '# written before the hook\nexport KEEP_ME=1\n' >"$e"
  before="$(head -2 "$e")"
  p="$(payload S1 startup)"
  hook "$p" "$e"
  check "exit 0" [ "$(rc_of "$p")" = 0 ]
  check "nothing on stderr" [ ! -s "$p.err" ]
  check "nothing on stdout with an env file" [ ! -s "$p.out" ]
  local want
  want="$(printf '%s\n' "$before" '# >>> koto-skills' \
    "export KOTO_ANCHOR='anchor-S1'" "export KOTO_DISPATCHER_ANCHOR='anchor-S1'" \
    'unset KOTO_DISPATCHER_PREFIX' \
    'unset NIWA_REAP_KEY' 'unset KOTO_AUTHORITY' 'unset KOTO_WAKE_WATCHER' \
    'unset KOTO_WAKE_WATCHER_ON' ':' '# <<< koto-skills')"
  check "env file holds the lines before it and one block" [ "$(cat "$e")" = "$want" ]
  p="$(payload S1 compact)"
  hook "$p" "$e"
  check "a second start replaces the block in place" [ "$(cat "$e")" = "$want" ]
  check "no temporary file is left" [ "$(ls -A "$T/session-env/S1")" = sessionstart-hook-1.sh ]
  local seen
  seen="$(NIWA_REAP_KEY=zz KOTO_ANCHOR=anchor-x KOTO_DISPATCHER_PREFIX=0123456789abcdef sh -c '. "$1" && echo "$KOTO_ANCHOR|$KOTO_DISPATCHER_ANCHOR|${NIWA_REAP_KEY-unset}|${KOTO_DISPATCHER_PREFIX-unset}"' sh "$e")"
  check "a shell sourcing it sees the own anchor, no niwa key and no inherited dispatcher prefix ($seen)" \
    [ "$seen" = "anchor-S1|anchor-S1|unset|unset" ]
}

test_env_file_cases() {
  local p ctx
  p="$(payload E1 startup)"
  hook "$p" -
  ctx="$(jq -r '.hookSpecificOutput.additionalContext' "$p.out")"
  check "unset env file: one export line as additionalContext ($ctx)" \
    [ "$ctx" = "export KOTO_ANCHOR='anchor-E1'" ]
  check "the event name is SessionStart" \
    [ "$(jq -r '.hookSpecificOutput.hookEventName' "$p.out")" = SessionStart ]

  mkdir -p "$T/session-env/E2"
  printf 'echo target\n' >"$T/target.sh"
  ln -s "$T/target.sh" "$T/session-env/E2/sessionstart-hook-1.sh"
  p="$(payload E2 startup)"
  hook "$p" "$T/session-env/E2/sessionstart-hook-1.sh"
  check "a symlinked env file's target is untouched" [ "$(cat "$T/target.sh")" = "echo target" ]
  check "a symlinked env file gets the additionalContext instead" \
    [ "$(jq -r '.hookSpecificOutput.additionalContext' "$p.out")" = "export KOTO_ANCHOR='anchor-E2'" ]

  local other
  other="$(envfile E9)"
  printf 'export NOT_MINE=1\n' >"$other"
  p="$(payload E3 startup)"
  hook "$p" "$other"
  check "another session's env file is untouched" [ "$(cat "$other")" = "export NOT_MINE=1" ]
  check "another session's env file gets the additionalContext instead" \
    [ "$(jq -r '.hookSpecificOutput.additionalContext' "$p.out")" = "export KOTO_ANCHOR='anchor-E3'" ]
}

# ===== One anchor per agent session =====

test_one_anchor_per_session() {
  local e p
  agent_start
  e="$(envfile S1)"
  for src in startup resume compact; do
    p="$(payload S1 "$src")"
    agent_hook "$p" "$e"
    check "$src names anchor-S1" [ "$(anchor_in "$e")" = anchor-S1 ]
  done
  check "start, resume and compaction open one anchor" [ "$(anchors)" = anchor-S1 ]

  # A session dispatched before the /clear.
  KOTO_ANCHOR=anchor-S1 init b
  tick_done b
  local e2
  e2="$(envfile S2)"
  p="$(payload S2 clear)"
  agent_hook "$p" "$e2"
  check "/clear's env file names the new id's anchor" [ "$(anchor_in "$e2")" = anchor-S2 ]
  check "the post-clear anchor links to the one before it" \
    has_key anchor-S2 koto/links/dispatched-by/anchor-S1
  local out
  out="$(prune_json --apply --all)"
  check "the session dispatched before the clear is kept" kept "$out" b
  check "the hierarchy of b reaches the anchor the environment names" \
    sh -c 'koto session hierarchy b --json | grep -q "\"anchor-S2\""'
  agent_stop
}

test_resume_cases() {
  local e p
  # Idle-closed: reads open again after the resume.
  e="$(envfile R1)"
  hook "$(payload R1 startup)" "$e"
  KOTO_ANCHOR=anchor-R1 init b
  tick_done b
  sleep 3
  check "an idle anchor holds nothing" \
    sh -c '[ "$(KOTO_RETENTION_IDLE_PERIOD=2s koto session hierarchy b --json | jq ".keepers | length")" = 0 ]'
  hook "$(payload R1 resume)" "$e"
  check "the resumed anchor holds b again" \
    sh -c 'KOTO_RETENTION_IDLE_PERIOD=2s koto session hierarchy b --json | jq -e ".keepers | map(.name) | index(\"anchor-R1\") != null" >/dev/null'
  check "resume of an idle anchor opens no successor" [ ! -d "$T/base/anchor-R1-s2" ]

  # Removed: reopens under the same name.
  e="$(envfile R2)"
  hook "$(payload R2 startup)" "$e"
  rm -rf "$T/base/anchor-R2"
  hook "$(payload R2 resume)" "$e"
  check "a removed anchor reopens under its name" [ -d "$T/base/anchor-R2" ]
  check "the env file names it" [ "$(anchor_in "$e")" = anchor-R2 ]

  # Observed close: a successor linked to the closed one.
  e="$(envfile R3)"
  NIWA_REAP_KEY=kr3 hook "$(payload R3 startup)" "$e"
  check "the close records the observed anchor" \
    [ "$(koto session anchor close --key=kr3 --harness-session=R3)" = "closed=1" ]
  hook "$(payload R3 resume)" "$e"
  check "a resume after an observed close names the successor" [ "$(anchor_in "$e")" = anchor-R3-s2 ]
  check "the successor links to the closed anchor" has_key anchor-R3-s2 koto/links/dispatched-by/anchor-R3

  # Migrated: a successor linked to the copy.
  e="$(envfile R4)"
  hook "$(payload R4 startup)" "$e"
  local log="$T/base/anchor-R4/koto-anchor-R4.state.jsonl" seq
  seq="$(tail -n1 "$log" | jq '.seq + 1')"
  jq -cn --argjson seq "$seq" '{seq: $seq, timestamp: (now | todateiso8601), type: "session_imported",
    payload: {from_workspace: "/elsewhere", from_session: "anchor-R4", from_session_id: "old", machine_id: "m"}}' >>"$log"
  hook "$(payload R4 resume)" "$e"
  check "a resume of a migrated anchor names the successor" [ "$(anchor_in "$e")" = anchor-R4-s2 ]
  check "the successor links to the migrated anchor" has_key anchor-R4-s2 koto/links/dispatched-by/anchor-R4

  # A resume under a new id finds its predecessor through the transcript.
  mkdir -p "$T/projects/one" "$T/projects/two"
  hook "$(payload R5 startup "$T/projects/one/R5.jsonl")" "$(envfile R5)"
  e="$(envfile R6)"
  hook "$(payload R6 resume "$T/projects/one/R5.jsonl")" "$e"
  check "a resume under a new id opens its own anchor" [ "$(anchor_in "$e")" = anchor-R6 ]
  check "it links to the anchor with the same transcript path" has_key anchor-R6 koto/links/dispatched-by/anchor-R5
  e="$(envfile R7)"
  hook "$(payload R7 resume "$T/projects/two/R5.jsonl")" "$e"
  check "it links to the anchor the transcript's name names" has_key anchor-R7 koto/links/dispatched-by/anchor-R5
}

# ===== No koto =====

test_no_koto() {
  local e p
  if env PATH=/usr/bin:/bin sh -c 'command -v koto' >/dev/null; then
    echo "  skip [$CURRENT]: koto is in /usr/bin or /bin"
    return
  fi
  e="$(envfile K1)"
  printf 'export BEFORE=1\n' >"$e"
  p="$(payload K1 startup)"
  PATH=/usr/bin:/bin hook "$p" "$e"
  check "exit 0 with no koto" [ "$(rc_of "$p")" = 0 ]
  check "nothing on stderr with no koto" [ ! -s "$p.err" ]
  check "nothing on stdout with no koto" [ ! -s "$p.out" ]
  check "the env file is untouched with no koto" [ "$(cat "$e")" = "export BEFORE=1" ]
  check "the guarded close form exits 0 with no koto" \
    env PATH=/usr/bin:/bin NIWA_REAP_KEY=k NIWA_SESSION_ID=K1 sh -c "$GUARDED_CLOSE"

  # A koto that fails every call, without a refusal: the shells get the
  # derived name, never the dispatcher's.
  mkdir -p "$T/stub"
  printf '#!/bin/sh\nexit 1\n' >"$T/stub/koto"
  chmod +x "$T/stub/koto"
  e="$(envfile K2)"
  p="$(payload K2 startup)"
  PATH="$T/stub:$PATH" KOTO_ANCHOR=anchor-dispatcher KOTO_DISPATCHER_ANCHOR=anchor-dispatcher \
    KOTO_DISPATCHER_PREFIX=0123456789abcdef hook "$p" "$e"
  check "exit 0 when koto fails" [ "$(rc_of "$p")" = 0 ]
  check "a failed open exports the derived name" [ "$(anchor_in "$e")" = anchor-K2 ]
  check "a failed open exports it as the dispatcher" grep -qx "export KOTO_DISPATCHER_ANCHOR='anchor-K2'" "$e"
  check "a failed open drops the inherited dispatcher prefix" grep -qx 'unset KOTO_DISPATCHER_PREFIX' "$e"
  check "a failed open never leaves the inherited prefix" sh -c '! grep -q 0123456789abcdef "$1"' sh "$e"
  check "a failed open never leaves the dispatcher's anchor" sh -c '! grep -q anchor-dispatcher "$1"' sh "$e"

  # A koto that refuses every call: the shells get no name at all.
  mkdir -p "$T/refuse"
  printf '#!/bin/sh\necho x >>"%s/refuse.calls"\nexit 2\n' "$T" >"$T/refuse/koto"
  chmod +x "$T/refuse/koto"
  e="$(envfile K4)"
  p="$(payload K4 startup)"
  PATH="$T/refuse:$PATH" KOTO_ANCHOR=anchor-dispatcher KOTO_DISPATCHER_ANCHOR=anchor-dispatcher \
    KOTO_DISPATCHER_PREFIX=0123456789abcdef hook "$p" "$e"
  check "exit 0 when koto refuses" [ "$(rc_of "$p")" = 0 ]
  check "nothing on stderr when koto refuses" [ ! -s "$p.err" ]
  check "a refused open unsets the anchor variables and the prefix" \
    grep -qx 'unset KOTO_ANCHOR KOTO_DISPATCHER_ANCHOR KOTO_DISPATCHER_PREFIX' "$e"
  check "a refused open never leaves the inherited prefix" sh -c '! grep -q 0123456789abcdef "$1"' sh "$e"
  check "a refused open exports nothing" sh -c '! grep -q "^export KOTO" "$1"' sh "$e"
  check "a refusal with an anchor-name dispatcher is retried only without the authority flag" \
    [ "$(wc -l <"$T/refuse.calls" | tr -d ' ')" = 2 ]

  # A koto that stalls is killed after the hook's limit (a copy of the hook
  # with a two-second limit, so the test doesn't wait out the real one).
  mkdir -p "$T/hang"
  printf '#!/bin/sh\necho $$ >"%s/hang.pid"\nexec sleep 60\n' "$T" >"$T/hang/koto"
  chmod +x "$T/hang/koto"
  e="$(envfile K3)"
  p="$(payload K3 startup)"
  PATH="$T/hang:$PATH" HOOK="$(fast_hook 2 3)" KOTO_ANCHOR=anchor-dispatcher \
    KOTO_DISPATCHER_ANCHOR=anchor-dispatcher hook "$p" "$e"
  local ms
  ms="$(cat "$p.ms")"
  check "a stalled koto is cut off within the limit (${ms} ms)" [ "$ms" -lt 6000 ]
  check "exit 0 when koto stalls" [ "$(rc_of "$p")" = 0 ]
  check "a stalled open exports the derived name" [ "$(anchor_in "$e")" = anchor-K3 ]
  check "a stalled open never leaves the dispatcher's anchor" sh -c '! grep -q anchor-dispatcher "$1"' sh "$e"
  check "the stalled koto is gone" sh -c '! kill -0 "$(cat "$1")" 2>/dev/null' sh "$T/hang.pid"
}

# ===== The anchor's own prefix =====

# prefix_koto <dir> <prefix line>: puts in <dir> a koto whose `session anchor
# open` prints an opened anchor for the harness session it is given, then
# <prefix line> (none when empty), as koto does under a cloud backend, and
# which fails every other call.
prefix_koto() {
  mkdir -p "$1"
  if [ -n "$2" ]; then
    printf '%s\n' "$2" >"$1/prefix-line"
  else
    : >"$1/prefix-line"
  fi
  cat >"$1/koto" <<EOF
#!/bin/sh
[ "\$1 \$2 \$3" = "session anchor open" ] || exit 1
for a in "\$@"; do
  case "\$a" in --harness-session=*) id="\${a#--harness-session=}" ;; esac
done
printf 'anchor=anchor-%s\nopened=new\nobserved=yes\norigin=none\n' "\$id"
cat "$1/prefix-line"
EOF
  chmod +x "$1/koto"
}

test_own_prefix() {
  local e p seen
  # Under a cloud backend: the open prints the anchor's prefix, and a shell
  # sourcing the block sees it in place of the one it inherited.
  prefix_koto "$T/cloud" 'prefix=fedcba9876543210'
  e="$(envfile P1)"
  p="$(payload P1 startup)"
  PATH="$T/cloud:$PATH" KOTO_DISPATCHER_ANCHOR=anchor-dispatcher \
    KOTO_DISPATCHER_PREFIX=0123456789abcdef hook "$p" "$e"
  check "exit 0 with a printed prefix" [ "$(rc_of "$p")" = 0 ]
  check "the block exports the anchor's own prefix, quoted like the anchor" \
    grep -qx "export KOTO_DISPATCHER_PREFIX='fedcba9876543210'" "$e"
  seen="$(KOTO_DISPATCHER_ANCHOR=anchor-dispatcher KOTO_DISPATCHER_PREFIX=0123456789abcdef \
    sh -c '. "$1" && echo "$KOTO_DISPATCHER_ANCHOR|${KOTO_DISPATCHER_PREFIX-unset}"' sh "$e")"
  check "a shell sourcing it sees its own anchor and prefix, not the inherited ones ($seen)" \
    [ "$seen" = "anchor-P1|fedcba9876543210" ]

  # A prefix line of another shape is never exported, and never quoted
  # into the file: the inherited prefix is still dropped.
  local bad
  for bad in "prefix=FEDCBA9876543210" "prefix=fedcba987654321" "prefix=fedcba9876543210x" \
    "prefix=fedcba98';touch \$HOME/pwned;'"; do
    prefix_koto "$T/bad" "$bad"
    e="$(envfile P2)"
    p="$(payload P2 startup)"
    PATH="$T/bad:$PATH" KOTO_DISPATCHER_PREFIX=0123456789abcdef hook "$p" "$e"
    check "a malformed prefix ($bad) is unset, not exported" grep -qx 'unset KOTO_DISPATCHER_PREFIX' "$e"
    check "a malformed prefix ($bad) never reaches the file" sh -c '! grep -q "KOTO_DISPATCHER_PREFIX=" "$1"' sh "$e"
    seen="$(KOTO_DISPATCHER_PREFIX=0123456789abcdef HOME="$T" sh -c '. "$1" && echo "${KOTO_DISPATCHER_PREFIX-unset}"' sh "$e")"
    check "a shell sourcing it has no prefix ($seen)" [ "$seen" = unset ]
    check "sourcing it runs nothing" [ ! -e "$T/pwned" ]
  done

  # Under the local backend no prefix is printed: the inherited one is
  # still dropped.
  prefix_koto "$T/local" ''
  e="$(envfile P3)"
  p="$(payload P3 startup)"
  PATH="$T/local:$PATH" KOTO_DISPATCHER_PREFIX=0123456789abcdef hook "$p" "$e"
  check "with no printed prefix the block unsets it" grep -qx 'unset KOTO_DISPATCHER_PREFIX' "$e"
  check "with no printed prefix the inherited one is gone" sh -c '! grep -q 0123456789abcdef "$1"' sh "$e"
}

# ===== A slow store =====

# A constant the hook's source sets on a line of its own: KOTO_LIMIT or
# HOOK_DEADLINE.
hook_const() {
  sed -n "s/^$1=\\([0-9][0-9]*\\)\$/\\1/p" "${2:-$HOOK}"
}

# fast_hook <limit> <deadline>: prints the path of a copy of the hook with
# those two in place of its own, so a test of a slow store waits seconds,
# not the real budget. Everything else is the hook as it is.
fast_hook() {
  local f="$T/fast-$1-$2/session-start.sh"
  if [ ! -f "$f" ]; then
    mkdir -p "${f%/*}"
    sed -e "s/^KOTO_LIMIT=[0-9]*\$/KOTO_LIMIT=$1/" \
      -e "s/^HOOK_DEADLINE=[0-9]*\$/HOOK_DEADLINE=$2/" "$HOOK" >"$f"
  fi
  printf '%s\n' "$f"
}

# The fast hook's limit, which the slow store outlasts.
FAST_LIMIT=2

# slow_koto: puts in $T/slow a koto whose `session anchor open` sleeps five
# seconds past the fast hook's limit, as an open against a slow store does,
# and which runs the real koto for every other call.
slow_koto() {
  mkdir -p "$T/slow"
  printf '#!/bin/sh\nif [ "$1 $2 $3" = "session anchor open" ]; then\n  echo $$ >>"%s/slow.pids"\n  exec sleep %s\nfi\nexec %s "$@"\n' \
    "$T" "$((FAST_LIMIT + 5))" "$(command -v koto)" >"$T/slow/koto"
  chmod +x "$T/slow/koto"
}

test_slow_open() {
  local limit deadline timeout e p ms pid fast
  # The real budget: twenty seconds a call, twenty-five for the synchronous
  # part, inside the hook's timeout with room to write the env file. An
  # open on a cloud store under load takes about five seconds (koto#985).
  limit="$(hook_const KOTO_LIMIT)"
  deadline="$(hook_const HOOK_DEADLINE)"
  timeout="$(jq -r '.hooks.SessionStart[0].hooks[0].timeout' "$HERE/../hooks.json")"
  check "the hook's per-call limit is twenty seconds (${limit:-none})" [ "$limit" = 20 ]
  check "the hook's deadline is twenty-five seconds (${deadline:-none})" [ "$deadline" = 25 ]
  check "the deadline, plus the watchdog's last tick and the env file, fits the hook's timeout (${timeout})" \
    [ "$((${deadline:-99} + 3))" -le "${timeout:-0}" ]
  check "the per-call limit is no more than the deadline" [ "${limit:-99}" -le "${deadline:-0}" ]
  fast="$(fast_hook "$FAST_LIMIT" "$((FAST_LIMIT + 1))")"
  check "the fast copy differs from the hook only in the two constants" \
    sh -c '[ "$(diff "$1" "$2" | grep -c "^[<>]")" = 4 ]' sh "$HOOK" "$fast"
  limit="$FAST_LIMIT"
  slow_koto

  e="$(envfile W1)"
  p="$(payload W1 startup)"
  PATH="$T/slow:$PATH" HOOK="$fast" hook "$p" "$e"
  ms="$(cat "$p.ms")"
  # The watchdog checks once a second, so it can outlast the limit by that.
  check "a slow open returns within the limit (${ms} ms)" [ "$ms" -lt $(((limit + 2) * 1000)) ]
  check "exit 0 when the open is slow" [ "$(rc_of "$p")" = 0 ]
  check "nothing on stderr when the open is slow" [ ! -s "$p.err" ]
  check "nothing on stdout with an env file" [ ! -s "$p.out" ]
  check "the env file exports the derived name as KOTO_ANCHOR" [ "$(anchor_in "$e")" = anchor-W1 ]
  check "the env file exports the derived name as KOTO_DISPATCHER_ANCHOR" \
    grep -qx "export KOTO_DISPATCHER_ANCHOR='anchor-W1'" "$e"
  check "a slow open writes no unset line" sh -c '! grep -q "^unset KOTO_ANCHOR" "$1"' sh "$e"
  check "the slow open ran" [ -s "$T/slow.pids" ]
  while IFS= read -r pid; do
    check "the slow open is gone" sh -c '! kill -0 "$1" 2>/dev/null' sh "$pid"
  done <"$T/slow.pids"
  check "no watcher runs for an anchor the open never printed" no_watchers_for anchor-W1

  # With no env file, the fallback names only an anchor the open printed.
  p="$(payload W2 startup)"
  PATH="$T/slow:$PATH" HOOK="$fast" hook "$p" -
  check "with no env file a slow open writes no additionalContext" [ ! -s "$p.out" ]

  # A worker started from W1's shell passes the derived name to its open.
  local ew origin
  ew="$(envfile W3)"
  p="$(payload W3 startup)"
  (. "$e" && hook "$p" "$ew")
  check "the worker's shells name its own anchor" [ "$(anchor_in "$ew")" = anchor-W3 ]
  check "the worker records the derived name as its dispatcher" \
    has_key anchor-W3 koto/links/dispatched-by/anchor-W1
  origin="$(koto session origin anchor-W3)"
  check "koto session origin reports the derived dispatcher ($origin)" \
    sh -c 'printf "%s" "$1" | jq -e ".origin.state == \"dispatched\" and .origin.dispatcher == \"anchor-W1\"" >/dev/null' sh "$origin"

  # A hostile id gives no derived name, however long the open would take.
  local id f
  for id in "a'b" 'a"b' '$(touch pwned)' "$(printf 'a\nb')"; do
    f="$(envfile "$id")"
    p="$(payload "$id" startup)"
    PATH="$T/slow:$PATH" HOOK="$fast" hook "$p" "$f"
    check "a hostile id exits 0 under a slow store" [ "$(rc_of "$p")" = 0 ]
    check "a hostile id writes nothing to stdout" [ ! -s "$p.out" ]
    check "a hostile id writes no export line" sh -c '! grep -q "^export " "$1"' sh "$f"
  done
  check "nothing in a hostile id ran" [ ! -e "$T/work/pwned" ]
}

# ===== The dispatcher value =====

# record_koto: puts in $T/rec a koto that appends each `session anchor open`
# call's arguments to $T/open.calls, one per line with a `--` line after the
# call, and runs the real koto.
record_koto() {
  mkdir -p "$T/rec"
  cat >"$T/rec/koto" <<EOF
#!/bin/sh
if [ "\$1 \$2 \$3" = "session anchor open" ]; then
  for a in "\$@"; do printf '%s\n' "\$a"; done >>"$T/open.calls"
  echo -- >>"$T/open.calls"
fi
exec "$(command -v koto)" "\$@"
EOF
  chmod +x "$T/rec/koto"
}

# old_koto: puts in $T/old a koto from before the origin record and before
# --record-authority: it refuses that flag, and refuses the whole open over
# a dispatcher that isn't an anchor name. It counts its calls in
# $T/old.calls.
old_koto() {
  mkdir -p "$T/old"
  cat >"$T/old/koto" <<EOF
#!/bin/sh
echo call >>"$T/old.calls"
for a in "\$@"; do
  case "\$a" in
    --record-authority) exit 2 ;;
    --dispatched-by=*)
      printf '%s\n' "\${a#--dispatched-by=}" | grep -Eqx 'anchor-[A-Za-z0-9_-]+(-s[0-9]+)?' || exit 2 ;;
  esac
done
exec "$(command -v koto)" "\$@"
EOF
  chmod +x "$T/old/koto"
}

# The value the recorded opens passed as --dispatched-by.
passed_dispatcher() {
  sed -n 's/^--dispatched-by=//p' "$T/open.calls"
}

opens_recorded() {
  grep -cx -- -- "$T/open.calls"
}

test_dispatcher_value() {
  local e p v origin
  record_koto

  # A value that isn't an anchor name reaches koto, which records it.
  e="$(envfile D1)"
  p="$(payload D1 startup)"
  PATH="$T/rec:$PATH" KOTO_DISPATCHER_ANCHOR='not an anchor!' hook "$p" "$e"
  check "exit 0 with a malformed dispatcher" [ "$(rc_of "$p")" = 0 ]
  check "nothing on stderr with a malformed dispatcher" [ ! -s "$p.err" ]
  check "the anchor opens with a malformed dispatcher" [ "$(anchor_in "$e")" = anchor-D1 ]
  check "the value is passed in --flag=value form" [ "$(passed_dispatcher)" = 'not an anchor!' ]
  origin="$(koto session origin anchor-D1)"
  check "koto records it as malformed ($origin)" \
    sh -c 'printf "%s" "$1" | jq -e ".origin.state == \"unrecorded\" and .origin.reason == \"malformed: not an anchor name\"" >/dev/null' sh "$origin"

  # A value over 256 bytes is cut to its first 256.
  : >"$T/open.calls"
  v="anchor-$(printf 'a%.0s' $(seq 293))"
  e="$(envfile D2)"
  p="$(payload D2 startup)"
  PATH="$T/rec:$PATH" KOTO_DISPATCHER_ANCHOR="$v" hook "$p" "$e"
  check "a 300-byte value is cut to its first 256 bytes" [ "$(passed_dispatcher)" = "${v:0:256}" ]
  check "the anchor opens with a long dispatcher" [ "$(anchor_in "$e")" = anchor-D2 ]

  # A cut that would split a character drops the whole character, so koto's
  # parser gets valid UTF-8 and the open runs once.
  : >"$T/open.calls"
  v="anchor-$(printf 'a%.0s' $(seq 248))"
  e="$(envfile D3)"
  p="$(payload D3 startup)"
  PATH="$T/rec:$PATH" KOTO_DISPATCHER_ANCHOR="$v"$'\xc3\xa9' hook "$p" "$e"
  check "a cut never splits a character" [ "$(passed_dispatcher)" = "$v" ]
  check "the open runs once" [ "$(opens_recorded)" = 1 ]
  check "the anchor opens when the cut drops a character" [ "$(anchor_in "$e")" = anchor-D3 ]

  # The same for a three-byte and a four-byte character the cut would split,
  # and a three-byte character that ends exactly at the bound is kept.
  local want n=0
  for want in "anchor-$(printf 'a%.0s' $(seq 247))|"$'\xe2\x82\xac' \
    "anchor-$(printf 'a%.0s' $(seq 246))|"$'\xf0\x9f\x98\x80' \
    "anchor-$(printf 'a%.0s' $(seq 246))"$'\xe2\x82\xac'"|bbbb"; do
    n=$((n + 1))
    : >"$T/open.calls"
    e="$(envfile "D6$n")"
    p="$(payload "D6$n" startup)"
    PATH="$T/rec:$PATH" KOTO_DISPATCHER_ANCHOR="${want%|*}${want#*|}" hook "$p" "$e"
    check "the cut keeps whole characters up to 256 bytes (case $n)" \
      [ "$(passed_dispatcher)" = "${want%|*}" ]
  done

  # KOTO_ANCHOR is the dispatcher when no KOTO_DISPATCHER_ANCHOR is set.
  : >"$T/open.calls"
  e="$(envfile D5)"
  p="$(payload D5 startup)"
  PATH="$T/rec:$PATH" KOTO_ANCHOR='also not an anchor' hook "$p" "$e"
  check "KOTO_ANCHOR is passed when it is the only one set" [ "$(passed_dispatcher)" = 'also not an anchor' ]

  # An older koto refuses the value: the hook opens again without it.
  old_koto
  e="$(envfile D4)"
  p="$(payload D4 startup)"
  PATH="$T/old:$PATH" KOTO_DISPATCHER_ANCHOR='not an anchor!' hook "$p" "$e"
  check "exit 0 when an older koto refuses the value" [ "$(rc_of "$p")" = 0 ]
  check "nothing on stderr when an older koto refuses the value" [ ! -s "$p.err" ]
  check "an older koto still opens the anchor" [ "$(anchor_in "$e")" = anchor-D4 ]
  check "without the value it refused" \
    sh -c '[ -z "$(koto context list anchor-D4 --prefix koto/links/dispatched-by/ | jq -r ".[]")" ]'
  check "after one refusal per flag combination" [ "$(wc -l <"$T/old.calls" | tr -d ' ')" = 4 ]
}

# ===== The observed marker =====

test_late_marker() {
  local e p dir
  agent_start
  e="$(envfile L1)"
  dir="$T/session-env/L1"
  local t0
  t0="$(date +%s)"
  p="$(payload L1 startup)"
  agent_hook "$p" "$e"
  check "no marker before niwa's line" sh -c '! koto context list anchor-L1 --prefix koto/anchor/ | grep -q observed'
  while [ $(($(date +%s) - t0)) -lt 30 ]; do sleep 1; done
  printf "export NIWA_REAP_KEY='key-late'\n" >"$dir/sessionstart-hook-0.sh"
  while ! observed anchor-L1 && [ $(($(date +%s) - t0)) -lt 180 ]; do sleep 2; done
  check "the anchor carries the marker within three minutes" observed anchor-L1
  check "the marker holds the unquoted value" \
    [ "$(koto session anchor close --key=key-late --harness-session=L1)" = "closed=1" ]
  check "the watcher logs its observe to the start's log" \
    grep -q ' source=watch call=observe status=0 .* watchdog=no' "$(log_of L1)"

  # Never written.
  e="$(envfile L2)"
  p="$(payload L2 startup)"
  agent_hook "$p" "$e"
  sleep 6
  check "with no line the anchor carries no marker" sh -c '! koto context list anchor-L2 --prefix koto/anchor/ | grep -q observed'
  check "the watcher is running while the agent process lives" watchers_for anchor-L2
  local seen
  seen="$(NIWA_REAP_KEY=leaked sh -c '. "$1" && echo "${NIWA_REAP_KEY-unset}"' sh "$e")"
  check "a child's shell sees no niwa variable ($seen)" [ "$seen" = unset ]
  agent_stop
  sleep 5
  check "the watcher exits once the agent process is gone" no_watchers_for anchor-L2
}

test_inherited_key() {
  local e p
  hook "$(payload P1 startup)" "$(envfile P1)"
  # A process launched from P1's shell: it inherits P1's variables, and niwa's
  # key reached it too.
  agent_start KOTO_ANCHOR=anchor-P1 KOTO_DISPATCHER_ANCHOR=anchor-P1 NIWA_REAP_KEY=kc
  e="$(envfile C1)"
  p="$(payload C1 startup)"
  agent_hook "$p" "$e"
  check "a child of an agent session gets no marker" sh -c '! koto context list anchor-C1 --prefix koto/anchor/ | grep -q observed'
  check "and starts no watcher" no_watchers_for anchor-C1
  check "it records its parent as dispatcher" has_key anchor-C1 koto/links/dispatched-by/anchor-P1
  check "its shells name its own anchor" [ "$(anchor_in "$e")" = anchor-C1 ]
  agent_stop

  e="$(envfile C2)"
  p="$(payload C2 startup)"
  KOTO_DISPATCHER_ANCHOR=anchor-P1 NIWA_REAP_KEY=kw hook "$p" "$e"
  check "a niwa worker records the marker" observed anchor-C2
  check "a niwa worker records its dispatcher" has_key anchor-C2 koto/links/dispatched-by/anchor-P1
  check "its close records it" [ "$(koto session anchor close --key=kw --harness-session=C2)" = "closed=1" ]
}

# ===== Retention with the hook's anchors =====

test_first_dispatch() {
  local ea eb p
  ea="$(envfile A1)"
  hook "$(payload A1 startup)" "$ea"
  # B starts from A's shell, before A ran any koto command of its own.
  eb="$(envfile B1)"
  p="$(payload B1 startup)"
  (. "$ea" && hook "$p" "$eb")
  check "B's anchor links to the dispatcher's" has_key anchor-B1 koto/links/dispatched-by/anchor-A1
  check "B's shells name B's own anchor" [ "$(anchor_in "$eb")" = anchor-B1 ]
  (. "$eb" && init b && printf 'done\n' | koto context add b result && tick_done b)
  check "b is held by B's anchor" has_key b koto/links/held-by/anchor-B1
  local out detail
  out="$(prune_json --apply --all)"
  check "a prune keeps b" kept "$out" b
  detail="$(kept_detail "$out" b)"
  case "$detail" in
    *anchor-A1*) ;;
    *) fail "the prune names the dispatcher's anchor ($detail)" ;;
  esac
  local before after
  before="$(hash_dir "$T/base/b")"
  (. "$ea" && koto context get b result >/dev/null && koto context exists b result)
  after="$(hash_dir "$T/base/b")"
  check "reads from A leave b byte-identical" [ "$before" = "$after" ]
}

test_idle_close() {
  export KOTO_RETENTION_IDLE_PERIOD=6s KOTO_RETENTION_KEEP=6s KOTO_RETENTION_STALE_AFTER=1h
  local ea out
  ea="$(envfile I1)"
  hook "$(payload I1 startup)" "$ea"
  (. "$ea" && init b && tick_done b)
  (. "$ea" && koto init s --template "$T/hook-loop.md" >/dev/null)
  local i
  for i in 1 2 3 4; do
    sleep 3
    (. "$ea" && koto next s --with-data '{"go": "more"}' >/dev/null)
    out="$(prune_json --apply --all)"
    check "b is kept while the agent session ticks ($i)" kept "$out" b
  done
  (. "$ea" && koto next s --with-data '{"go": "stop"}' >/dev/null)
  out="$(prune_json)"
  check "inside the idle period b is kept" kept "$out" b
  case "$(kept_detail "$out" b)" in
    *anchor-I1*) ;;
    *) fail "the prune names the anchor ($(kept_detail "$out" b))" ;;
  esac
  sleep 7
  local release
  release="$(koto session hierarchy b --json | jq -c '.retention.release')"
  check "after the idle period the anchor's idle close releases b ($release)" \
    sh -c 'printf "%s" "$1" | jq -e ".member == \"anchor-I1\" and .close_kind == \"idle\"" >/dev/null' sh "$release"
  out="$(prune_json --apply --all)"
  check "inside the retention b is kept" kept "$out" b
  local wait_s
  wait_s="$(until_passes b)"
  [ "$wait_s" -gt 0 ] && sleep $((wait_s + 1))
  out="$(prune_json --apply --all)"
  check "after the retention b is removed" removed "$out" b
  # The removal lists the anchor with its idle-close instant as its stop.
  check "the removal names the idle close" \
    sh -c 'printf "%s" "$1" | jq -e --argjson rel "$2" ".removed | map(select(.name == \"anchor-I1\" and .stopped_at == \$rel.at)) | length == 1" >/dev/null' \
    sh "$out" "$release"
  unset KOTO_RETENTION_IDLE_PERIOD KOTO_RETENTION_KEEP KOTO_RETENTION_STALE_AFTER
}

test_bare_shell() {
  export KOTO_RETENTION_KEEP=4s
  local out
  init d
  init b --dispatched-by d
  tick_done b
  out="$(prune_json --apply --all)"
  check "b is kept while its dispatcher is open" kept "$out" b
  tick_done d
  out="$(prune_json --apply --all)"
  check "b is kept for the retention after its dispatcher finishes" kept "$out" b
  local wait_s
  wait_s="$(until_passes b)"
  [ "$wait_s" -gt 0 ] && sleep $((wait_s + 1))
  out="$(prune_json --apply --all)"
  check "then b is removed" removed "$out" b
  unset KOTO_RETENTION_KEEP
}

test_no_niwa_hierarchy() {
  local ea er out before after
  check "no niwa variable is set" [ -z "$(compgen -v NIWA_)" ]
  ea="$(envfile N1)"
  hook "$(payload N1 startup)" "$ea"
  er="$(envfile N2)"
  hook "$(payload N2 startup)" "$er"
  (. "$ea" && init p && init c --parent p && init g --parent c &&
    printf 'x\n' | koto context add c result && printf 'y\n' | koto context add g result &&
    tick_done g && tick_done c)
  out="$(prune_json --apply --all)"
  check "a finished child is kept" kept "$out" c
  check "a finished grandchild is kept" kept "$out" g
  before="$(hash_dir "$T/base/c")$(hash_dir "$T/base/g")"
  (. "$er" && koto context get c result >/dev/null && koto context exists g result)
  after="$(hash_dir "$T/base/c")$(hash_dir "$T/base/g")"
  check "reads from another agent session leave them byte-identical" [ "$before" = "$after" ]
  (. "$ea" && tick_done p)
  out="$(prune_json --apply --all)"
  check "a finished parent is kept" kept "$out" p
  check "its children stay with it" sh -c 'printf "%s" "$1" | jq -e ".kept | map(.name) | (index(\"c\") != null and index(\"g\") != null)" >/dev/null' sh "$out"
}

# ===== Injection and cross-anchor cases =====

test_injection() {
  local e p before id
  e="$(envfile evil)"
  printf 'export UNTOUCHED=1\n' >"$e"
  before="$(cat "$e")"
  for id in "a'b" "\$(touch $T/pwned)" "a\"b" "$(printf 'a%.0s' $(seq 129))"; do
    p="$(payload "$id" startup)"
    hook "$p" "$e"
    check "a bad id exits 0" [ "$(rc_of "$p")" = 0 ]
    check "a bad id writes nothing to stdout" [ ! -s "$p.out" ]
  done
  p="$(raw_payload '{"session_id":"a\nb","source":"startup"}')"
  hook "$p" "$e"
  check "a newline in the id writes nothing" [ ! -s "$p.out" ]
  p="$(raw_payload '{"session_id":"`touch pwned`","source":"startup"}')"
  hook "$p" "$e"
  check "bad ids leave the env file untouched" [ "$(cat "$e")" = "$before" ]
  check "bad ids open no anchor" [ -z "$(anchors)" ]
  check "nothing in an id ran" [ ! -e "$T/pwned" ]
  check "nothing in an id ran in the working directory" [ ! -e "$T/work/pwned" ]

  # Values that start with a dash are values, not flags.
  e="$(envfile -lead)"
  p="$(payload -lead startup -transcript.jsonl)"
  NIWA_REAP_KEY=-key hook "$p" "$e"
  check "an id starting with a dash opens its anchor" [ "$(anchor_in "$e")" = anchor--lead ]
  check "a key starting with a dash is recorded" observed anchor--lead

  # A watcher reads its siblings and never sources them, and writes only
  # into the anchor it names.
  hook "$(payload O1 startup)" "$(envfile O1)"
  local other_before
  other_before="$(hash_dir "$T/base/anchor-O1")"
  agent_start
  e="$(envfile V1)"
  {
    printf 'touch %s/sourced\n' "$T"
    printf "export NIWA_REAP_KEY='\$(touch %s/pwned2)'\n" "$T"
    printf "export NIWA_REAP_KEY='bad key'\n"
    printf "export NIWA_REAP_KEY='kv'\n"
  } >"$T/session-env/V1/sessionstart-hook-0.sh"
  p="$(payload V1 startup)"
  agent_hook "$p" "$e"
  local i=0
  while ! observed anchor-V1 && [ "$i" -lt 15 ]; do sleep 1; i=$((i + 1)); done
  check "the watcher records the valid key" observed anchor-V1
  check "the watcher never sources a sibling" [ ! -e "$T/sourced" ]
  check "the watcher never runs a value" [ ! -e "$T/pwned2" ]
  check "the valid key is the one recorded" \
    [ "$(koto session anchor close --key=kv --harness-session=V1)" = "closed=1" ]
  # A watcher started with another anchor in its environment.
  hook "$(payload V2 startup)" -
  KOTO_ANCHOR=anchor-O1 bash "$HOOK" --watch-key anchor-V2 "$T/session-env/V1" "" &
  local wpid=$!
  i=0
  while ! observed anchor-V2 && [ "$i" -lt 15 ]; do sleep 1; i=$((i + 1)); done
  kill "$wpid" 2>/dev/null
  check "the watcher marks the anchor it names" observed anchor-V2
  check "and never the one in its environment" [ "$(hash_dir "$T/base/anchor-O1")" = "$other_before" ]
  agent_stop
}

# ===== Release authority =====

# The authorities an anchor's hierarchy query shows, as compact JSON, or
# `null` when it records none.
authorities() {
  koto session hierarchy "$1" --json | jq -c '[.authorities, .unknown_authorities]'
}

# Whether sourcing an env file leaves KOTO_AUTHORITY unset, in a shell that
# had it.
sourced_unsets_authority() {
  KOTO_AUTHORITY=release-pin bash -c '. "$1" && [ -z "${KOTO_AUTHORITY+x}" ]' sh "$1"
}

# unpin_rc <session> <anchor> [VAR=value ...]: the exit code of an unpin
# under that anchor.
unpin_rc() {
  local name="$1" anchor="$2"
  shift 2
  env KOTO_ANCHOR="$anchor" "$@" koto session unpin "$name" >"$T/unpin.out"
  echo $?
}

test_authority() {
  local e p rc
  init P
  koto next P --with-data '{"go": "yes"}' --no-cleanup >/dev/null
  koto session pin P --reason keep >/dev/null
  check "P is pinned" [ -f "$T/base/P/ctx/koto/links/pin" ]

  # A start handed release-pin records it in its anchor, and the session's
  # shells don't carry it.
  e="$(envfile A1)"
  p="$(payload A1 startup)"
  KOTO_AUTHORITY=release-pin hook "$p" "$e"
  check "exit 0" [ "$(rc_of "$p")" = 0 ]
  check "nothing on stderr" [ ! -s "$p.err" ]
  check "the anchor records release-pin" [ "$(authorities anchor-A1)" = '[["release-pin"],[]]' ]
  check "the env file unsets KOTO_AUTHORITY" grep -qx 'unset KOTO_AUTHORITY' "$e"
  check "a shell that sources it carries no KOTO_AUTHORITY" sourced_unsets_authority "$e"

  # A `claude -p` child launched from that shell: its start sees the env
  # file's environment, so it is handed nothing, and its anchor can't unpin.
  local child
  child="$(envfile C1)"
  KOTO_AUTHORITY=release-pin bash -c '. "$1" && printf "%s\t%s\n" "$2" "$3" | perl -e "$4"' \
    sh "$e" "$(payload C1 startup)" "$child" "$AGENT_PL"
  check "the child's anchor records nothing" [ "$(authorities anchor-C1)" = '[null,null]' ]
  rc="$(unpin_rc P anchor-C1)"
  check "unpin under the child's anchor exits 2 (got $rc)" [ "$rc" = 2 ]
  check "and names release-pin" grep -q release-pin "$T/unpin.out"
  check "P stays pinned" sh -c 'koto session list --pinned --json | jq -e "map(.name) == [\"P\"]" >/dev/null'

  # A start handed nothing whose anchor records nothing leaves its context
  # as it was.
  local before
  before="$(hash_dir "$T/base/anchor-C1/ctx")"
  hook "$(payload C1 compact)" "$child"
  check "a start handed nothing changes no context file" [ "$(hash_dir "$T/base/anchor-C1/ctx")" = "$before" ]

  # The anchor handed release-pin unpins; a later start handed nothing
  # clears it.
  rc="$(unpin_rc P anchor-A1)"
  check "unpin under the handed anchor exits 0 (got $rc)" [ "$rc" = 0 ]
  check "the release names the anchor and the authority" [ "$(jq -c \
    '[.released.released_by, .released.authority]' "$T/unpin.out")" = '["anchor-A1","release-pin"]' ]
  koto session pin P --reason again >/dev/null
  hook "$(payload A1 resume)" "$e"
  check "a later start handed nothing clears the record" [ "$(authorities anchor-A1)" = '[[],[]]' ]
  rc="$(unpin_rc P anchor-A1 KOTO_AUTHORITY=release-pin)"
  check "and its anchor can't unpin, even with the variable exported (got $rc)" [ "$rc" = 2 ]

  # An unknown name is recorded as unknown.
  KOTO_AUTHORITY=bogus hook "$(payload B1 startup)" "$(envfile B1)"
  check "bogus is unknown" [ "$(authorities anchor-B1)" = '[[],["bogus"]]' ]

  # A koto from before --record-authority refuses the flag: the hook opens
  # the anchor without it.
  mkdir -p "$T/old"
  printf '#!/bin/sh\nfor a in "$@"; do [ "$a" = --record-authority ] && exit 2; done\nexec %s "$@"\n' \
    "$(command -v koto)" >"$T/old/koto"
  chmod +x "$T/old/koto"
  e="$(envfile O1)"
  PATH="$T/old:$PATH" KOTO_AUTHORITY=release-pin hook "$(payload O1 startup)" "$e"
  check "an older koto still opens the anchor" [ "$(anchor_in "$e")" = anchor-O1 ]
  check "and records no authority" [ "$(authorities anchor-O1)" = '[null,null]' ]
}

# ===== The wake program =====

# What an anchor records of its wake program, as `<name>|<path>`, each `-`
# when not recorded.
wake_of() {
  local dir="$T/base/$1/ctx/koto/wake" name=- on=-
  [ -f "$dir/watcher" ] && name="$(cat "$dir/watcher")"
  [ -f "$dir/watcher_on" ] && on="$(cat "$dir/watcher_on")"
  printf '%s|%s\n' "$name" "$on"
}

test_wake_watcher() {
  local e p long
  # A start handed a wake program records it and its switch, and the
  # session's shells carry neither variable.
  e="$(envfile W1)"
  p="$(payload W1 startup)"
  KOTO_WAKE_WATCHER=waker KOTO_WAKE_WATCHER_ON="$T/a switch" hook "$p" "$e"
  check "exit 0" [ "$(rc_of "$p")" = 0 ]
  check "nothing on stderr" [ ! -s "$p.err" ]
  check "the anchor records both ($(wake_of anchor-W1))" [ "$(wake_of anchor-W1)" = "waker|$T/a switch" ]
  check "the result line doesn't mention it" sh -c '! grep -q wake_watcher "$1"' sh "$(log_of W1)"
  check "a shell that sources the env file carries neither" \
    env KOTO_WAKE_WATCHER=waker KOTO_WAKE_WATCHER_ON=/x bash -c \
    '. "$1" && [ -z "${KOTO_WAKE_WATCHER+x}${KOTO_WAKE_WATCHER_ON+x}" ]' sh "$e"

  # A resume handed it records it again, and one handed nothing clears it.
  KOTO_WAKE_WATCHER=other KOTO_WAKE_WATCHER_ON="$T/on" hook "$(payload W1 resume)" "$e"
  check "a resume records what it was handed" [ "$(wake_of anchor-W1)" = "other|$T/on" ]
  hook "$(payload W1 resume)" "$e"
  check "a start handed nothing clears both" [ "$(wake_of anchor-W1)" = "-|-" ]

  # A /clear gives the session a new id, so its anchor is another root.
  KOTO_WAKE_WATCHER=waker hook "$(payload W2 clear)" "$(envfile W2)"
  check "a cleared session's anchor records it" [ "$(wake_of anchor-W2)" = "waker|-" ]

  # A malformed name or path records neither and never costs the anchor.
  long="/$(printf 'a%.0s' $(seq 1020))"
  local n=0 v name on
  for v in 'no spaces|/on' 'waker|relative' "waker|$long"$'\xe2\x82\xac'x "waker|/a"$'\x01'b \
    "$(printf 'a%.0s' $(seq 65))|/on" $'w\xff|/on' '--x y|/on'; do
    n=$((n + 1))
    name="${v%%|*}"
    on="${v#*|}"
    e="$(envfile "X$n")"
    p="$(payload "X$n" startup)"
    KOTO_WAKE_WATCHER="$name" KOTO_WAKE_WATCHER_ON="$on" hook "$p" "$e"
    check "a malformed value still opens the anchor (case $n)" [ "$(anchor_in "$e")" = "anchor-X$n" ]
    check "and records neither (case $n: $(wake_of "anchor-X$n"))" [ "$(wake_of "anchor-X$n")" = "-|-" ]
    check "and the result line says so (case $n)" \
      grep -q ' result anchor=.* wake_watcher=invalid$' "$(log_of "X$n")"
  done

  # A koto from before the flags refuses them: the hook opens again without
  # them, and the authority is still recorded.
  mkdir -p "$T/old"
  printf '#!/bin/sh\nfor a in "$@"; do case "$a" in --wake-watcher*) exit 2 ;; esac; done\nexec %s "$@"\n' \
    "$(command -v koto)" >"$T/old/koto"
  chmod +x "$T/old/koto"
  e="$(envfile O2)"
  p="$(payload O2 startup)"
  PATH="$T/old:$PATH" KOTO_AUTHORITY=release-pin KOTO_WAKE_WATCHER=waker KOTO_WAKE_WATCHER_ON=/on \
    hook "$p" "$e"
  check "an older koto still opens the anchor" [ "$(anchor_in "$e")" = anchor-O2 ]
  check "records no wake program" [ "$(wake_of anchor-O2)" = "-|-" ]
  check "and still records the authority" [ "$(authorities anchor-O2)" = '[["release-pin"],[]]' ]
}

# ===== The outcome log =====

# The outcome log of a session id, under the test's HOME.
log_of() {
  printf '%s\n' "$HOME/.koto/anchor-hook/$1.log"
}

test_outcome_log() {
  local e p log
  # A start that opens its anchor logs the open and the result.
  e="$(envfile G1)"
  p="$(payload G1 startup)"
  NIWA_REAP_KEY=key-g1 hook "$p" "$e"
  log="$(log_of G1)"
  check "a start writes its log" [ -f "$log" ]
  check "the open is logged with its status, time and limit" \
    grep -Eq '^[0-9T:Z-]+ source=startup call=open status=0 ms=[0-9]+ limit=2[0-5] watchdog=no$' "$log"
  check "the result names the anchor and what the shells got" \
    grep -Eq ' source=startup result anchor=anchor-G1 exported=anchor-G1 prefix=no$' "$log"
  check "the log directory is private to the user" \
    sh -c '[ "$(ls -ld "$1" | cut -c1-10)" = drwx------ ]' sh "${log%/*}"
  check "no error scratch file is left" sh -c '! ls -A "$1" | grep -q "^\.err"' sh "${log%/*}"

  # A watchdog kill is logged as fired, with the derived name exported.
  slow_koto
  e="$(envfile G2)"
  p="$(payload G2 startup)"
  PATH="$T/slow:$PATH" HOOK="$(fast_hook "$FAST_LIMIT" "$((FAST_LIMIT + 1))")" hook "$p" "$e"
  log="$(log_of G2)"
  check "a killed open is logged as fired" \
    grep -Eq " source=startup call=open status=(143|137) ms=[0-9]+ limit=$FAST_LIMIT watchdog=fired\$" "$log"
  check "a killed open's result names no anchor and the derived export" \
    grep -q ' result anchor=- exported=anchor-G2 prefix=no$' "$log"
  check "a killed open is still exported under the derived name" [ "$(anchor_in "$e")" = anchor-G2 ]

  # koto's first stderr line is kept, on one line and cut short.
  mkdir -p "$T/noisy"
  cat >"$T/noisy/koto" <<'KOTO'
#!/bin/sh
printf 'store unreachable: connection reset\nsecond line\n' >&2
exit 3
KOTO
  chmod +x "$T/noisy/koto"
  e="$(envfile G3)"
  p="$(payload G3 startup)"
  PATH="$T/noisy:$PATH" hook "$p" "$e"
  log="$(log_of G3)"
  check "a failed open logs its status and koto's first stderr line" \
    grep -q ' call=open status=3 .* watchdog=no err=store unreachable: connection reset$' "$log"
  check "only the first stderr line is kept" sh -c '! grep -q "second line" "$1"' sh "$log"
  check "nothing on the hook's stderr when koto fails" [ ! -s "$p.err" ]

  # A symlinked log directory is never written through.
  mkdir -p "$T/elsewhere" "$HOME/.koto"
  rm -rf "$HOME/.koto/anchor-hook"
  ln -s "$T/elsewhere" "$HOME/.koto/anchor-hook"
  e="$(envfile G4)"
  p="$(payload G4 startup)"
  hook "$p" "$e"
  check "a symlinked log directory gets nothing" sh -c '[ -z "$(ls -A "$1")" ]' sh "$T/elsewhere"
  check "the start still opens its anchor" [ "$(anchor_in "$e")" = anchor-G4 ]
  rm -f "$HOME/.koto/anchor-hook"

  # KOTO_HOME moves the log with koto's root.
  mkdir -p "$T/kotohome"
  e="$(envfile G5)"
  p="$(payload G5 startup)"
  PATH="$T/noisy:$PATH" KOTO_HOME="$T/kotohome" hook "$p" "$e"
  check "KOTO_HOME holds the log" [ -f "$T/kotohome/anchor-hook/G5.log" ]

  # A log past its size moves whole to .1.
  log="$(log_of G6)"
  mkdir -p "${log%/*}"
  head -c 70000 /dev/zero | tr '\0' 'x' >"$log"
  e="$(envfile G6)"
  p="$(payload G6 startup)"
  PATH="$T/noisy:$PATH" hook "$p" "$e"
  check "a log past its size moves to .1" [ -f "$log.1" ]
  check "the new log starts small" [ "$(wc -c <"$log" | tr -d ' ')" -lt 4096 ]

  # A start removes the logs untouched for more than LOG_DAYS whole days,
  # and keeps the rest.
  local days old
  days="$(hook_const LOG_DAYS)"
  check "logs are kept fourteen days (${days:-none})" [ "$days" = 14 ]
  old="${log%/*}/G7old.log"
  printf 'old\n' >"$old"
  printf 'old\n' >"$old.1"
  touch -t 202001010000 "$old" "$old.1"
  ln -s "$old" "${log%/*}/G7link.log"
  touch -h -t 202001010000 "${log%/*}/G7link.log" 2>/dev/null || true
  e="$(envfile G7)"
  p="$(payload G7 startup)"
  PATH="$T/noisy:$PATH" hook "$p" "$e"
  check "an old log is removed" [ ! -e "$old" ]
  check "an old rotated log is removed" [ ! -e "$old.1" ]
  check "a recent log stays" [ -f "$log" ]
  check "a symlink is left alone" [ -L "${log%/*}/G7link.log" ]
}

# ===== The deadline =====

# A refused open with the authority flag retries without it; the retry gets
# only what is left of the deadline, and nothing when none is left.
test_deadline() {
  local e p log ms limit
  mkdir -p "$T/late"
  cat >"$T/late/koto" <<KOTO
#!/bin/sh
for a in "\$@"; do
  if [ "\$a" = --record-authority ]; then
    sleep 2
    echo "error: unexpected argument --record-authority" >&2
    exit 2
  fi
done
echo \$\$ >>"$T/late.pids"
exec sleep 60
KOTO
  chmod +x "$T/late/koto"

  e="$(envfile D1)"
  p="$(payload D1 startup)"
  PATH="$T/late:$PATH" HOOK="$(fast_hook 3 4)" hook "$p" "$e"
  ms="$(cat "$p.ms")"
  log="$(log_of D1)"
  check "the refused first open is logged with koto's line" \
    grep -q ' call=open status=2 .* limit=3 watchdog=no err=error: unexpected argument --record-authority$' "$log"
  limit="$(sed -n 's/.* call=open status=1[34][0-9] ms=[0-9]* limit=\([0-9]*\) watchdog=fired$/\1/p' "$log")"
  check "the retry gets what is left of the deadline, not a full limit (${limit:-none})" \
    sh -c '[ -n "$1" ] && [ "$1" -lt 3 ]' sh "$limit"
  check "the hook ends within the deadline and the watchdog's tick (${ms} ms)" [ "$ms" -lt 6500 ]
  check "the retry is gone" sh -c '! kill -0 "$(cat "$1")" 2>/dev/null' sh "$T/late.pids"
  check "the shells get the derived name" [ "$(anchor_in "$e")" = anchor-D1 ]

  # With no time left, koto isn't run at all.
  : >"$T/late.pids"
  e="$(envfile D2)"
  p="$(payload D2 startup)"
  PATH="$T/late:$PATH" HOOK="$(fast_hook 3 0)" hook "$p" "$e"
  log="$(log_of D2)"
  check "a call with no time left is logged as skipped" \
    grep -q ' call=open status=124 ms=0 limit=0 watchdog=skipped$' "$log"
  check "a call with no time left doesn't run koto" [ ! -s "$T/late.pids" ]
  check "the shells still get the derived name" [ "$(anchor_in "$e")" = anchor-D2 ]
}

# ===== An open the watchdog cut off =====

# An open killed after it created the anchor but before it recorded the
# reap key leaves an anchor with no observed marker (seen on a loaded cloud
# store, koto#985). That state must not break origin or close, and a later
# start with the key completes it.
# half_koto: puts in $T/half a koto whose `session anchor open` creates the
# anchor without its observed marker and then hangs past the fast hook's
# limit, as an open cut off between creating the anchor and recording the
# reap key does. Every other call runs the real koto.
half_koto() {
  local real
  real="$(command -v koto)"
  mkdir -p "$T/half"
  cat >"$T/half/koto" <<EOF
#!/bin/sh
if [ "\$1 \$2 \$3" = "session anchor open" ]; then
  shift 3
  for a in "\$@"; do
    shift
    case "\$a" in --observed-key=*) ;; *) set -- "\$@" "\$a" ;; esac
  done
  "$real" session anchor open "\$@" >/dev/null 2>&1
  echo \$\$ >>"$T/half.pids"
  exec sleep $((FAST_LIMIT + 5))
fi
exec "$real" "\$@"
EOF
  chmod +x "$T/half/koto"
}

test_killed_open() {
  local e p out fast pid
  fast="$(fast_hook "$FAST_LIMIT" "$((FAST_LIMIT + 1))")"
  half_koto
  e="$(envfile X1)"
  p="$(payload X1 startup)"
  NIWA_REAP_KEY=key-x1 PATH="$T/half:$PATH" HOOK="$fast" hook "$p" "$e"
  check "the half open ran" [ -s "$T/half.pids" ]
  while IFS= read -r pid; do
    check "the watchdog killed the half open" sh -c '! kill -0 "$1" 2>/dev/null' sh "$pid"
  done <"$T/half.pids"
  check "the log records the kill" grep -q "call=open .* watchdog=fired" "$(log_of X1)"
  check "the shells got the derived name" [ "$(anchor_in "$e")" = anchor-X1 ]
  check "the half-made anchor exists" [ -d "$T/base/anchor-X1" ]
  check "it carries no marker" sh -c '! koto context list anchor-X1 --prefix koto/anchor/ | grep -q observed'
  out="$(koto session origin anchor-X1)"
  check "origin reads it ($out)" sh -c 'printf "%s" "$1" | jq -e ".origin.state == \"none\"" >/dev/null' sh "$out"
  out="$(koto session anchor close --key=key-x1 --harness-session=X1)"
  check "a close with the key closes nothing and succeeds ($out)" [ "$out" = closed=0 ]

  # The next start of the same session carries the key and completes it.
  e="$(envfile X1)"
  p="$(payload X1 compact)"
  NIWA_REAP_KEY=key-x1 hook "$p" "$e"
  check "the next start continues the anchor" [ "$(anchor_in "$e")" = anchor-X1 ]
  check "the next start records the marker" observed anchor-X1
  out="$(koto session anchor close --key=key-x1 --harness-session=X1)"
  check "then the close records it ($out)" [ "$out" = closed=1 ]
}

# ===== The synchronous part's time =====

test_timing() {
  local i p e times=() t
  for i in $(seq 1 20); do
    e="$(envfile "T$i")"
    p="$(payload "T$i" startup)"
    hook "$p" "$e"
    times+=("$(cat "$p.ms")")
  done
  local sorted p50 p95
  sorted="$(printf '%s\n' "${times[@]}" | sort -n)"
  p50="$(printf '%s\n' "$sorted" | sed -n 10p)"
  p95="$(printf '%s\n' "$sorted" | sed -n 19p)"
  echo "  timing: 20 starts, p50 ${p50} ms, p95 ${p95} ms (each a startup with an env file and a detached watcher)"
  if [ -n "${CI:-}" ] || [ "${KOTO_HOOK_TIMING:-}" = enforce ]; then
    check "p95 of the synchronous part under 300 ms (${p95} ms)" [ "$p95" -lt 300 ]
  fi
}

ALL="test_block test_env_file_cases test_one_anchor_per_session test_resume_cases
test_no_koto test_own_prefix test_slow_open test_dispatcher_value test_late_marker test_inherited_key test_first_dispatch
test_idle_close test_bare_shell test_no_niwa_hierarchy test_injection test_authority
test_wake_watcher test_outcome_log test_deadline test_killed_open test_timing"

selected="${*:-$ALL}"
for t in $selected; do
  case "$t" in test_*) ;; *) t="test_$t" ;; esac
  CURRENT="$t"
  echo "$t"
  setup
  "$t"
  teardown
done

if [ "$FAILED" -ne 0 ]; then
  echo "session-start.test.sh: FAILED"
  exit 1
fi
echo "session-start.test.sh: all passed"
