#!/usr/bin/env bash
# Tests for hooks/pre-tool-use-agent.sh, on a fixed payload matrix.
#
#   pre-tool-use-agent.test.sh
#
# Every case runs the hook under `env -i`, so the only environment it sees is
# the PATH, AI_AGENT and CLAUDE_CODE_SESSION_ATTENDED the case gives it; a
# copy of the test runner's own harness variables can't leak in. The PATH is
# a directory of symlinks to bash, cat, jq and env plus a stub `koto`, or
# the same without jq, or without koto. env is there for the rewritten
# commands that start with it; the hook itself doesn't use it.
#
# A case either expects a rewrite or expects silence. For a rewrite, the hook
# must exit 0 and print one JSON object whose only key is hookSpecificOutput,
# holding exactly hookEventName PreToolUse and updatedInput, and updatedInput
# must equal the payload's tool_input with `command` replaced by the expected
# prefix followed by the original command. For silence, the hook must exit 0
# and print nothing.
#
# Some rewrite cases then run the rewritten command with bash, in a scratch
# directory whose stub koto writes the KOTO_AGENT_ID and KOTO_RUN_MODE it
# was started with, and check that koto saw exactly the prefix's values.
# Hostile payload values carry `$(...)` and backticks that would create a
# sentinel file if anything evaluated them; no case may create it.
#
# A second part, at the end, tests hooks/pre-tool-use-wait.sh against a real
# koto binary; its header says where the binary comes from.
# It needs python3 for the cases that give a hook a socket as standard input.
#
# The suite exits 1 if any case fails.
#
# shellcheck disable=SC2016
# (payloads hold `$(` and backticks that must reach the hook unexpanded.)

set -u
export LC_ALL=C

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
HOOK="$HERE/../pre-tool-use-agent.sh"
NAME="pre-tool-use-agent.test.sh"

if ! command -v jq >/dev/null 2>&1; then
  echo "$NAME: jq is not on the PATH; the suite needs it to build and read payloads" >&2
  exit 2
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

SENT="$TMP/sentinel"
SEEN="$TMP/seen"

# Three PATHs: full (bash, cat, jq, koto), no-jq, no-koto.
mkdir "$TMP/full" "$TMP/nojq" "$TMP/nokoto" "$TMP/run"
for c in bash cat jq; do
  p="$(command -v "$c")" || {
    echo "$NAME: $c is not on the PATH" >&2
    exit 2
  }
  ln -s "$p" "$TMP/full/$c"
  [ "$c" = jq ] || ln -s "$p" "$TMP/nojq/$c"
  ln -s "$p" "$TMP/nokoto/$c"
done
printf '#!%s\nprintf "%%s|%%s\\n" "${KOTO_AGENT_ID-<unset>}" "${KOTO_RUN_MODE-<unset>}" >>"%s"\n' \
  "$(command -v bash)" "$SEEN" >"$TMP/koto"
chmod +x "$TMP/koto"
ln -s "$TMP/koto" "$TMP/full/koto"
ln -s "$TMP/koto" "$TMP/nojq/koto"
ln -s "$TMP/koto" "$TMP/run/koto"
# The rewritten commands run with the full PATH, and some start with `env`.
ln -s "$(command -v env)" "$TMP/full/env"

NEW='claude-code_2-1-322_harness'
OLD='claude-code_2-1-68_harness'

failures=0
passed=0

# payload COMMAND [AGENT_ID_JSON]: a PreToolUse Bash payload. AGENT_ID_JSON is
# a JSON value for agent_id, or empty for none.
payload() {
  jq -cn --arg cmd "$1" --argjson aid "${2:-null}" --arg has "${2:+1}" '
    {session_id: "s-1", cwd: "/tmp", hook_event_name: "PreToolUse",
     tool_name: "Bash", tool_input: {command: $cmd, description: "d"},
     tool_use_id: "toolu_1"}
    + (if $has == "1" then {agent_id: $aid} else {} end)'
}

# run_hook PATHDIR AI_AGENT ATTENDED PAYLOAD: sets $out to the hook's stdout
# and $rc to its exit status.
run_hook() {
  printf '%s' "$4" | env -i PATH="$1" AI_AGENT="$2" CLAUDE_CODE_SESSION_ATTENDED="$3" \
    "$TMP/full/bash" "$HOOK" >"$TMP/out"
  rc=$?
  out="$(cat "$TMP/out")"
}

fail() {
  failures=$((failures + 1))
  echo "FAIL [$1] $2"
}

# expect_silent NAME PAYLOAD [AI_AGENT] [ATTENDED] [PATHDIR]
expect_silent() {
  run_hook "${5:-$TMP/full}" "${3-$NEW}" "${4-1}" "$2"
  if [ "$rc" -ne 0 ]; then
    fail "$1" "exit $rc, want 0"
  elif [ -n "$out" ]; then
    fail "$1" "printed $out, want nothing"
  else
    passed=$((passed + 1))
  fi
}

# expect_prefix NAME PAYLOAD AI_AGENT ATTENDED PREFIX [SEEN_LINE]
# SEEN_LINE, when given, is what the stub koto must record when the rewritten
# command runs.
expect_prefix() {
  local cmd
  run_hook "$TMP/full" "$3" "$4" "$2"
  if [ "$rc" -ne 0 ]; then
    fail "$1" "exit $rc, want 0"
    return
  fi
  if ! jq -e --argjson in "$2" --arg p "$5" '
      (keys == ["hookSpecificOutput"])
      and (.hookSpecificOutput | keys == ["hookEventName", "updatedInput"])
      and .hookSpecificOutput.hookEventName == "PreToolUse"
      and .hookSpecificOutput.updatedInput == ($in.tool_input | .command = $p + .command)
    ' <<<"$out" >/dev/null 2>&1; then
    fail "$1" "output $out, want the command prefixed with '$5'"
    return
  fi
  if [ $# -ge 6 ]; then
    cmd="$(jq -j '.hookSpecificOutput.updatedInput.command' <<<"$out")"
    rm -f "$SEEN"
    (cd "$TMP/run" && env -i PATH="$TMP/full" "$TMP/full/bash" -c "$cmd" >/dev/null 2>&1)
    if [ "$(head -n 1 "$SEEN" 2>/dev/null)" != "$6" ]; then
      fail "$1" "koto saw '$(head -n 1 "$SEEN" 2>/dev/null)', want '$6'"
      return
    fi
  fi
  passed=$((passed + 1))
}

# --- The agent ---------------------------------------------------------------

expect_prefix sub-agent "$(payload 'koto next wf' '"sub-1"')" "" "" \
  'KOTO_AGENT_ID=sub-1 ' 'sub-1|<unset>'
expect_prefix sub-agent-harness-attended "$(payload 'koto next wf' '"a2bda8d7dba15842f"')" "$NEW" 1 \
  'KOTO_AGENT_ID=a2bda8d7dba15842f KOTO_RUN_MODE=attended ' 'a2bda8d7dba15842f|attended'
expect_prefix sub-agent-old-harness "$(payload 'koto next wf' '"sub-1"')" "$OLD" 1 \
  'KOTO_AGENT_ID=sub-1 '
expect_prefix main-attended "$(payload 'koto next wf')" "$NEW" 1 \
  'KOTO_AGENT_ID=main KOTO_RUN_MODE=attended ' 'main|attended'
expect_prefix main-unattended "$(payload 'koto next wf')" "$NEW" 0 \
  'KOTO_AGENT_ID=main KOTO_RUN_MODE=unattended ' 'main|unattended'
expect_prefix main-run-mode-unreported "$(payload 'koto next wf')" "$NEW" "" \
  'KOTO_AGENT_ID=main ' 'main|<unset>'
expect_prefix main-run-mode-odd "$(payload 'koto next wf')" "$NEW" "yes" \
  'KOTO_AGENT_ID=main '
expect_prefix main-exactly-2-1-69 "$(payload 'koto next wf')" 'claude-code_2-1-69_harness' 0 \
  'KOTO_AGENT_ID=main KOTO_RUN_MODE=unattended '
expect_prefix main-3-0-0 "$(payload 'koto next wf')" 'claude-code_3-0-0_harness' 1 \
  'KOTO_AGENT_ID=main KOTO_RUN_MODE=attended '
expect_prefix agent-id-255 "$(payload 'koto x' "\"$(printf 'a%.0s' $(seq 255))\"")" "" "" \
  "KOTO_AGENT_ID=$(printf 'a%.0s' $(seq 255)) "
expect_prefix agent-id-dots "$(payload 'koto x' '"Sub_2.b-c"')" "" "" 'KOTO_AGENT_ID=Sub_2.b-c '
# A sub-agent's id needs no harness check, but its run mode does.
expect_prefix sub-agent-no-ai-agent-attended "$(payload 'koto next wf' '"sub-1"')" "" 1 \
  'KOTO_AGENT_ID=sub-1 ' 'sub-1|<unset>'
expect_prefix main-2-2-0 "$(payload 'koto next wf')" 'claude-code_2-2-0_harness' 1 \
  'KOTO_AGENT_ID=main KOTO_RUN_MODE=attended '
expect_prefix main-zero-padded "$(payload 'koto next wf')" 'claude-code_02-01-069_harness' 1 \
  'KOTO_AGENT_ID=main KOTO_RUN_MODE=attended '
expect_prefix trailing-newlines-kept "$(payload $'koto next wf\n\n' '"sub-1"')" "" "" 'KOTO_AGENT_ID=sub-1 '

# Ambiguous: nothing says the caller is the main agent.
expect_silent main-no-ai-agent "$(payload 'koto next wf')" ""
expect_silent main-old-harness "$(payload 'koto next wf')" "$OLD"
expect_silent main-2-0-999 "$(payload 'koto next wf')" 'claude-code_2-0-999_harness'
expect_silent main-shell-copy "$(payload 'koto next wf')" 'claude-code_2-1-322_agent'
expect_silent main-ai-agent-junk "$(payload 'koto next wf')" 'claude-code_2-1-322_harness; touch x'
expect_silent main-ai-agent-other "$(payload 'koto next wf')" 'cursor_1-0-0_harness'
expect_silent main-1-9-99 "$(payload 'koto next wf')" 'claude-code_1-9-99_harness'
expect_silent main-no-suffix "$(payload 'koto next wf')" 'claude-code_2-1-322'
expect_silent main-huge-component "$(payload 'koto next wf')" 'claude-code_2-1-99999999999999999999_harness'

# Invalid agent ids change nothing, even when the harness check passes.
for bad in '"-lead"' '".lead"' '""' '"a b"' '"a;b"' '"a\nb"' '"sub-1\n"' '"a/b"' '"a$b"' \
  '"$(touch SENT)"' '"`touch SENT`"' '"a'"'"'b"' '"é"' 'null' '7' '["a"]' '{"a":1}' \
  "\"$(printf 'a%.0s' $(seq 256))\""; do
  expect_silent "bad-agent-id ${bad:0:24}" "$(payload 'koto next wf' "${bad//SENT/$SENT}")"
done

# --- Commands that don't run koto ------------------------------------------

for cmd in 'ls -la' 'echo koto' 'kotox next' 'koto-like x' 'ko to' 'xkoto' 'mykoto/kotoo' \
  '/usr/bin/kotox next' 'koto.sh next' \
  'cd x && koto next' '(koto next)' '{ koto next; }' 'time koto next' 'nohup koto next' \
  'exec koto next' 'command koto next' 'sudo koto next' '! koto next' 'env -i koto next' \
  'env -u X koto next' 'FOO="a b" koto next' 'FOO=$(id) koto next' 'FOO=`id` koto next' \
  'FOO=$HOME koto next' "FOO='x' koto next" 'FOO=a\ b koto next' 'FOO=* koto next' \
  'FOO=~/x koto next' '"ko"to next' 'k\oto next' '$(echo koto) next' 'koto>out' \
  'koto(x)' '# koto next' '' ' ' 'KOTO_AGENT_ID=x koto next' 'KOTO_RUN_MODE=attended koto next' \
  'koto next; echo $KOTO_AGENT_ID'; do
  expect_silent "not-koto: $cmd" "$(payload "$cmd" '"sub-1"')"
done
expect_silent "leading newline" "$(payload $'\nkoto next' '"sub-1"')"
expect_silent "carriage return after koto" "$(payload $'koto\r\nnext' '"sub-1"')"
expect_silent "nul in command" '{"tool_name":"Bash","tool_input":{"command":"koto next\u0000"},"agent_id":"sub-1"}'

# --- Commands that do run koto -----------------------------------------------

P='KOTO_AGENT_ID=sub-1 KOTO_RUN_MODE=attended '
S='sub-1|attended'
# koto_case runs the rewritten command too; koto_case_text only checks the
# text, for commands whose own arguments would run `$(...)` when executed.
koto_case() { expect_prefix "koto: $1" "$(payload "$1" '"sub-1"')" "$NEW" 1 "$P" "$S"; }
koto_case_text() { expect_prefix "koto: $1" "$(payload "$1" '"sub-1"')" "$NEW" 1 "$P"; }
koto_case 'koto'
koto_case 'koto next wf'
koto_case '  koto next wf'
koto_case $'\tkoto next wf'
koto_case 'koto next wf | cat'
koto_case 'koto next wf|cat'
koto_case 'koto next wf && echo done'
koto_case 'koto next wf; koto status wf'
koto_case 'koto next wf & wait'
koto_case 'koto next wf;true'
koto_case_text 'koto next wf&'
koto_case 'koto a && koto b'
koto_case_text '/usr/local/bin/koto next wf'
koto_case_text 'koto next "a b" '"'"'c\d'"'"' e\ f'
koto_case 'koto next wf 2>&1 | cat'
koto_case '"koto" next wf'
koto_case "'koto' next wf"
koto_case 'env koto next wf'
koto_case 'env FOO=1 koto next wf'
koto_case 'FOO=1 BAR=x/y:z koto next wf'
koto_case 'FOO= koto next wf'
koto_case 'FOO=1 env BAR=2 koto next wf'
koto_case "$TMP/koto next wf"
koto_case './koto next wf'
koto_case_text 'koto next "$(touch '"$SENT"')" `touch '"$SENT"'`'
koto_case $'koto next wf\nkoto status wf'
koto_case_text $'koto context add wf k <<\'EOF\'\n$(touch '"$SENT"')\nEOF'
koto_case 'koto decisions record wf --with-data '"'"'{"choice":"a;b|c&d$(x)`y`"}'"'"''

# Fields beside command survive untouched, including hostile ones.
expect_prefix "extra tool_input fields" \
  "$(jq -cn '{tool_name:"Bash",agent_id:"sub-1",
     tool_input:{command:"koto next",timeout:5000,run_in_background:true,description:"$(x) `y`; z"}}')" \
  "" "" 'KOTO_AGENT_ID=sub-1 '

# --- The call isn't a Bash call, or can't be read ----------------------------

expect_silent "not bash" '{"tool_name":"Read","tool_input":{"command":"koto next"},"agent_id":"sub-1"}'
expect_silent "no tool_input" '{"tool_name":"Bash","agent_id":"sub-1"}'
expect_silent "command not a string" '{"tool_name":"Bash","tool_input":{"command":["koto"]},"agent_id":"sub-1"}'
expect_silent "payload not an object" '["Bash"]'
expect_silent "malformed json" '{"tool_name":"Bash","tool_input":{"command":"koto next"'
expect_silent "empty payload" ''

# --- Missing tools -------------------------------------------------------------

expect_silent "koto not installed" "$(payload 'koto next wf' '"sub-1"')" "$NEW" 1 "$TMP/nokoto"
expect_silent "koto not installed, main" "$(payload 'koto next wf')" "$NEW" 1 "$TMP/nokoto"
expect_silent "jq not installed" "$(payload 'koto next wf' '"sub-1"')" "$NEW" 1 "$TMP/nojq"

if [ -e "$SENT" ]; then
  fail "sentinel" "a payload value was evaluated: $SENT exists"
fi

# =============================================================================
# hooks/pre-tool-use-wait.sh: a tool call that isn't exempt ends a declared
# wait (DESIGN-declared-waits.md, Decisions 2 and 6).
#
# These cases run the hook against a real koto, since what they check is the
# wait koto records and ends: KOTO_BIN when set, else the newer of the
# repository's target/release/koto and target/debug/koto (CARGO_TARGET_DIR
# honoured). Each case gets a scratch home holding the session `wf`, the
# root anchor for harness session `h1`, and a wait recorded under
# KOTO_ANCHOR=anchor-h1, so the flag `<koto home>/waits/h1` is there. The
# hook runs under `env -i` with a PATH of bash, cat, jq, mkdir and koto only.
# =============================================================================

WAIT_HOOK="$HERE/../pre-tool-use-wait.sh"
ROOT="$(cd "$HERE/../../../.." && pwd)"

KOTO_REAL="${KOTO_BIN:-}"
if [ -z "$KOTO_REAL" ]; then
  tdir="${CARGO_TARGET_DIR:-$ROOT/target}"
  case "$tdir" in /*) ;; *) tdir="$ROOT/$tdir" ;; esac
  for k in "$tdir/release/koto" "$tdir/debug/koto"; do
    if [ -x "$k" ] && { [ -z "$KOTO_REAL" ] || [ "$k" -nt "$KOTO_REAL" ]; }; then
      KOTO_REAL="$k"
    fi
  done
fi
if [ -z "$KOTO_REAL" ] || [ ! -x "$KOTO_REAL" ]; then
  echo "$NAME: no koto binary for the wait hook cases; build one (cargo build) or set KOTO_BIN" >&2
  exit 2
fi

mkdir "$TMP/wbin" "$TMP/wnojq" "$TMP/wstub"
for c in bash cat jq mkdir; do ln -s "$(command -v "$c")" "$TMP/wbin/$c"; done
for c in bash cat mkdir; do ln -s "$(command -v "$c")" "$TMP/wnojq/$c"; done
ln -s "$KOTO_REAL" "$TMP/wbin/koto"
ln -s "$KOTO_REAL" "$TMP/wnojq/koto"
# Stubs that only record that they ran, for the no-flag cases.
for c in bash cat mkdir; do ln -s "$(command -v "$c")" "$TMP/wstub/$c"; done
for c in koto jq; do
  printf '#!%s\necho ran >>"%s"\n' "$(command -v bash)" "$TMP/stub-ran" >"$TMP/wstub/$c"
  chmod +x "$TMP/wstub/$c"
done

WAIT_DEF='---
name: wf
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      verdict:
        type: enum
        values: [again, finish]
        required: true
    transitions:
      - target: work
        when:
          verdict: again
      - target: done
        when:
          verdict: finish
  done:
    terminal: true
---

## work

Work.

## done

Done.
'
WAIT_ITEMS='[{"kind":"checks","ref":"0123456789abcdef0123456789abcdef01234567","checks":["build"],"signal":{"kind":"task","id":"b7"}}]'

# wk ARGS...: koto in the case's scratch home $W.
wk() {
  env -i PATH="$TMP/wbin" HOME="$W" KOTO_HOME="$W/kh" KOTO_SESSIONS_BASE="$W/sessions" \
    "$TMP/wbin/koto" "$@"
}

# wait_home [noset]: a fresh scratch home in $W with the session and the
# anchor, and, unless `noset`, a wait recorded under anchor-h1.
wait_home() {
  W="$(mktemp -d "$TMP/w.XXXXXX")"
  mkdir -p "$W/sessions" "$W/kh"
  printf '%s' "$WAIT_DEF" | wk init wf --from-stdin >/dev/null
  wk session anchor open --harness-session h1 --source startup >/dev/null
  printf '%s' "$WAIT_ITEMS" >"$W/items.json"
  if [ "${1:-}" != noset ]; then
    env -i PATH="$TMP/wbin" HOME="$W" KOTO_HOME="$W/kh" KOTO_SESSIONS_BASE="$W/sessions" \
      KOTO_ANCHOR=anchor-h1 "$TMP/wbin/koto" wait set wf --items @"$W/items.json" >/dev/null
  fi
}

# wpayload TOOL [COMMAND] [SESSION_ID_JSON]: a PreToolUse payload for TOOL.
wpayload() {
  jq -cn --arg tool "$1" --arg cmd "${2-}" --argjson sid "${3:-\"h1\"}" '
    {session_id: $sid, transcript_path: "/tmp/t.jsonl", cwd: "/tmp",
     hook_event_name: "PreToolUse", tool_name: $tool,
     tool_input: (if $tool == "Bash" then {command: $cmd, description: "d"}
                  else {file_path: "/tmp/x", old_string: "a", new_string: "b"} end),
     tool_use_id: "toolu_1"}'
}

# socket.py PAYLOAD_FILE COMMAND...: runs COMMAND with a socket as its
# standard input, sends it the payload, closes the sending side, and exits as
# the command did. Claude Code gives a hook a socket, and no shell syntax
# makes one.
PYTHON="$(command -v python3)" || {
  echo "$NAME: python3 is not on the PATH; the socket cases need it" >&2
  exit 2
}
cat >"$TMP/socket.py" <<'PY'
import socket, subprocess, sys

payload = open(sys.argv[1], "rb").read()
ours, theirs = socket.socketpair()
hook = subprocess.Popen(sys.argv[2:], stdin=theirs)
theirs.close()
try:
    ours.sendall(payload)
    ours.shutdown(socket.SHUT_WR)
except OSError:
    pass  # the command ended before it read everything
sys.exit(hook.wait())
PY

# run_wait_hook PAYLOAD [PATHDIR]: runs the hook in $W; sets $rc and $out.
# The payload comes through a pipe, or through a socket when VIA is `socket`.
run_wait_hook() {
  if [ "${VIA:-pipe}" = socket ]; then
    printf '%s' "$1" >"$TMP/payload"
    env -i PATH="${2:-$TMP/wbin}" HOME="$W" KOTO_HOME="$W/kh" KOTO_SESSIONS_BASE="$W/sessions" \
      "$PYTHON" -I "$TMP/socket.py" "$TMP/payload" "$TMP/wbin/bash" "$WAIT_HOOK" >"$TMP/wout"
    rc=$?
    out="$(cat "$TMP/wout")"
    return
  fi
  printf '%s' "$1" | env -i PATH="${2:-$TMP/wbin}" HOME="$W" KOTO_HOME="$W/kh" \
    KOTO_SESSIONS_BASE="$W/sessions" "$TMP/wbin/bash" "$WAIT_HOOK" >"$TMP/wout"
  rc=$?
  out="$(cat "$TMP/wout")"
}

# ended_reason: the wait's ended_reason, `null` while it stands.
ended_reason() {
  wk wait show wf --format v1 | jq -r '.wait.ended_reason'
}

# expect_wait NAME PAYLOAD ends|stands [PATHDIR]
expect_wait() {
  wait_home
  run_wait_hook "$2" "${4:-$TMP/wbin}"
  local reason
  reason="$(ended_reason)"
  if [ "$rc" -ne 0 ] || [ -n "$out" ]; then
    fail "$1" "exit $rc, output '$out'; want exit 0 and no output"
  elif [ "$3" = ends ] && [ "$reason" != activity ]; then
    fail "$1" "ended_reason $reason, want activity"
  elif [ "$3" = ends ] && [ -e "$W/kh/waits/h1" ]; then
    fail "$1" "the wait ended but the flag is still there"
  elif [ "$3" = stands ] && [ "$reason" != null ]; then
    fail "$1" "ended_reason $reason, want the wait in effect"
  elif [ "$3" = stands ] && [ ! -e "$W/kh/waits/h1" ]; then
    fail "$1" "the wait stands but the flag is gone"
  else
    passed=$((passed + 1))
  fi
}

# --- Calls that end the wait -------------------------------------------------

expect_wait "wait: an Edit ends it" "$(wpayload Edit)" ends
expect_wait "wait: a Read ends it" "$(wpayload Read)" ends
expect_wait "wait: a non-koto Bash call ends it" "$(wpayload Bash 'make')" ends
expect_wait "wait: koto status && make ends it" "$(wpayload Bash 'koto status wf && make')" ends
expect_wait "wait: PATH=/tmp koto status ends it" "$(wpayload Bash 'PATH=/tmp koto status wf')" ends
expect_wait "wait: koto next ends it" "$(wpayload Bash 'koto next wf')" ends
expect_wait "wait: KOTO_WAIT_KEEP=1 make ends it" "$(wpayload Bash 'KOTO_WAIT_KEEP=1 make')" ends
expect_wait "wait: koto status piped ends it" "$(wpayload Bash 'koto status wf | cat')" ends
expect_wait "wait: koto status with a substitution ends it" "$(wpayload Bash 'koto status $(echo wf)')" ends
expect_wait "wait: koto status redirected ends it" "$(wpayload Bash 'koto status wf >out')" ends
expect_wait "wait: two lines end it" "$(wpayload Bash $'koto status wf\nmake')" ends
expect_wait "wait: koto context add ends it" "$(wpayload Bash 'koto context add wf k --from-file f')" ends
expect_wait "wait: a tool with no name ends it" '{"session_id":"h1","tool_input":{}}' ends

# --- Calls that leave it in effect -------------------------------------------

expect_wait "wait: koto wait show leaves it" "$(wpayload Bash 'koto wait show wf --format v1')" stands
expect_wait "wait: koto status leaves it" "$(wpayload Bash 'koto status wf')" stands
expect_wait "wait: koto context get leaves it" "$(wpayload Bash 'koto context get wf k')" stands
expect_wait "wait: koto decisions list leaves it" "$(wpayload Bash 'koto decisions list wf')" stands
expect_wait "wait: koto session list leaves it" "$(wpayload Bash 'koto session list')" stands
expect_wait "wait: KOTO_ assignment then inert koto leaves it" \
  "$(wpayload Bash 'KOTO_AGENT_ID=sub-1 koto status wf')" stands
expect_wait "wait: koto wait set with JSON items leaves it" \
  "$(wpayload Bash "koto wait set wf --items '$WAIT_ITEMS'")" stands
expect_wait "wait: the question tool leaves it" "$(wpayload AskUserQuestion)" stands

# --- The stamp ---------------------------------------------------------------

# A koto call writes the stamp, even before the waits directory exists, and
# a wait set through the hook records activity_hook: seen.
wait_home noset
run_wait_hook "$(wpayload Bash "koto wait set wf --items @$W/items.json")"
if [ ! -f "$W/kh/waits/h1.hook" ]; then
  fail "wait: stamp on a koto call" "no stamp at kh/waits/h1.hook"
else
  passed=$((passed + 1))
fi
seen="$(env -i PATH="$TMP/wbin" HOME="$W" KOTO_HOME="$W/kh" KOTO_SESSIONS_BASE="$W/sessions" \
  KOTO_ANCHOR=anchor-h1 "$TMP/wbin/koto" wait set wf --items @"$W/items.json" | jq -r '.wait.activity_hook')"
if [ "$seen" = seen ]; then passed=$((passed + 1)); else
  fail "wait: set through the hook" "activity_hook $seen, want seen"
fi
for cmd in 'koto status wf' 'koto next wf' 'KOTO_X=1 koto status wf && make'; do
  wait_home
  rm -f "$W/kh/waits/h1.hook"
  run_wait_hook "$(wpayload Bash "$cmd")"
  if [ -f "$W/kh/waits/h1.hook" ]; then passed=$((passed + 1)); else
    fail "wait: stamp on '$cmd'" "no stamp"
  fi
done
for cmd in 'make' 'PATH=/tmp koto status wf'; do
  wait_home
  run_wait_hook "$(wpayload Bash "$cmd")"
  if [ ! -e "$W/kh/waits/h1.hook" ]; then passed=$((passed + 1)); else
    fail "wait: no stamp on '$cmd'" "a stamp was written"
  fi
done
# A symlink planted at the stamp's path is not written through, whether its
# target exists (it would be truncated) or not (it would be created), and a
# wait set afterwards records unseen: the link is no stamp.
for target in kept missing; do
  wait_home noset
  mkdir -p -m 700 "$W/kh/waits"
  if [ "$target" = kept ]; then printf 'keep me' >"$W/victim"; fi
  ln -s "$W/victim" "$W/kh/waits/h1.hook"
  run_wait_hook "$(wpayload Bash 'koto status wf')"
  via_link="$(env -i PATH="$TMP/wbin" HOME="$W" KOTO_HOME="$W/kh" KOTO_SESSIONS_BASE="$W/sessions" \
    KOTO_ANCHOR=anchor-h1 "$TMP/wbin/koto" wait set wf --items @"$W/items.json" | jq -r '.wait.activity_hook')"
  if [ "$rc" -ne 0 ] || [ -n "$out" ]; then
    fail "wait: stamp symlink, target $target" "hook exit $rc, output '$out'"
  elif [ ! -L "$W/kh/waits/h1.hook" ]; then
    fail "wait: stamp symlink, target $target" "the link was replaced"
  elif [ "$target" = kept ] && [ "$(cat "$W/victim")" != 'keep me' ]; then
    fail "wait: stamp symlink, target $target" "the link's target was written"
  elif [ "$target" = missing ] && [ -e "$W/victim" ]; then
    fail "wait: stamp symlink, target $target" "the link's target was created"
  elif [ "$via_link" != unseen ]; then
    fail "wait: stamp symlink, target $target" "activity_hook $via_link, want unseen"
  else
    passed=$((passed + 1))
  fi
done
# With no hook run, set records unseen.
wait_home noset
unseen="$(env -i PATH="$TMP/wbin" HOME="$W" KOTO_HOME="$W/kh" KOTO_SESSIONS_BASE="$W/sessions" \
  KOTO_ANCHOR=anchor-h1 "$TMP/wbin/koto" wait set wf --items @"$W/items.json" | jq -r '.wait.activity_hook')"
if [ "$unseen" = unseen ]; then passed=$((passed + 1)); else
  fail "wait: set with no hook run" "activity_hook $unseen, want unseen"
fi

# --- How the payload arrives -------------------------------------------------

# The hook sees the same payload through a socket, as Claude Code sends it, and
# through a pipe: a small one, and one larger than either one's buffer.
BIG="$(head -c 1000000 /dev/zero | tr '\0' 'x' | jq -Rsc '
  {session_id: "h1", cwd: "/tmp", hook_event_name: "PreToolUse", tool_name: "Write",
   tool_input: {file_path: "/tmp/x", content: .}, tool_use_id: "toolu_1"}')"
for VIA in socket pipe; do
  wait_home noset
  run_wait_hook "$(wpayload Bash "koto wait set wf --items @$W/items.json")"
  hook="$(env -i PATH="$TMP/wbin" HOME="$W" KOTO_HOME="$W/kh" KOTO_SESSIONS_BASE="$W/sessions" \
    KOTO_ANCHOR=anchor-h1 "$TMP/wbin/koto" wait set wf --items @"$W/items.json" | jq -r '.wait.activity_hook')"
  if [ "$rc" -ne 0 ] || [ -n "$out" ]; then
    fail "wait: a koto call through a $VIA" "exit $rc, output '$out'; want exit 0 and no output"
  elif [ ! -f "$W/kh/waits/h1.hook" ] || [ "$hook" != seen ]; then
    fail "wait: a koto call through a $VIA" "no stamp, and the wait set after it reads \`activity_hook: $hook\`"
  else
    passed=$((passed + 1))
  fi
  expect_wait "wait: a Read through a $VIA ends it" "$(wpayload Read)" ends
  expect_wait "wait: koto status through a $VIA leaves it" "$(wpayload Bash 'koto status wf')" stands
  expect_wait "wait: a 1 MB Write through a $VIA ends it" "$BIG" ends
done
VIA=pipe

# The other hook of this event reads the same socket.
payload 'koto next wf' '"sub-1"' >"$TMP/payload"
run_hook "$TMP/full" "$NEW" 1 "$(cat "$TMP/payload")"
via_socket="$(env -i PATH="$TMP/full" AI_AGENT="$NEW" CLAUDE_CODE_SESSION_ATTENDED=1 \
  "$PYTHON" -I "$TMP/socket.py" "$TMP/payload" "$TMP/full/bash" "$HOOK")"
if [ -n "$out" ] && [ "$via_socket" = "$out" ]; then passed=$((passed + 1)); else
  fail "pre-tool-use-agent.sh through a socket" "printed '$via_socket', and '$out' through a pipe"
fi

# A payload cut off inside the command is no koto call: the whole command
# isn't known. It counts as any other call, so it ends the wait and leaves no
# stamp.
CUT='{"session_id":"h1","tool_name":"Bash","tool_input":{"command":"koto status wf'
expect_wait "wait: a cut-off koto command ends it" "$CUT" ends
if [ ! -e "$W/kh/waits/h1.hook" ]; then passed=$((passed + 1)); else
  fail "wait: a cut-off koto command writes no stamp" "a stamp was written"
fi

# stopped.py COMMAND...: starts COMMAND in a process group of its own, sends it
# the start of a payload through a socket that stays open, and stops the group
# with SIGTERM once COMMAND waits in a program it started for the read. Prints
# `ended` when COMMAND ends within 2 seconds and the group is empty then.
cat >"$TMP/stopped.py" <<'PY'
import os, signal, socket, subprocess, sys, time

ours, theirs = socket.socketpair()
hook = subprocess.Popen(sys.argv[1:], stdin=theirs, start_new_session=True)
theirs.close()
ours.sendall(b'{"session_id":"h1","tool_name":"Bash","tool_input":{"command":"koto next wf')


def group():
    ps = subprocess.run(
        ["ps", "-A", "-o", "pgid=", "-o", "stat="], stdout=subprocess.PIPE, text=True
    ).stdout
    rows = [line.split() for line in ps.splitlines()]
    return sum(1 for pgid, stat in rows if int(pgid) == hook.pid and stat[0] != "Z")


until = time.monotonic() + 10
while group() < 2 and time.monotonic() < until:
    time.sleep(0.05)
if group() < 2 or hook.poll() is not None:
    sys.exit("the hook wasn't waiting for the rest of its payload")
os.killpg(hook.pid, signal.SIGTERM)
try:
    hook.wait(2)
except subprocess.TimeoutExpired:
    os.killpg(hook.pid, signal.SIGKILL)
    sys.exit("the hook went on after the stop signal")
until = time.monotonic() + 2
while group() > 0 and time.monotonic() < until:
    time.sleep(0.05)
if group() > 0:
    os.killpg(hook.pid, signal.SIGKILL)
    sys.exit("a program the hook started is still there")
print("ended")
PY
# Input that never ends holds the hook until the harness stops it. It is gone
# at once then, with the `cat` it reads with, and it has written and ended
# nothing.
wait_home
stopped="$(env -i PATH="$TMP/wbin:/usr/bin:/bin" HOME="$W" KOTO_HOME="$W/kh" KOTO_SESSIONS_BASE="$W/sessions" \
  "$PYTHON" -I "$TMP/stopped.py" "$TMP/wbin/bash" "$WAIT_HOOK" 2>&1)"
if [ "$stopped" != ended ]; then
  fail "wait: stopped while it reads" "$stopped"
elif [ "$(ended_reason)" != null ] || [ ! -e "$W/kh/waits/h1" ]; then
  fail "wait: stopped while it reads" "the wait ended"
elif [ -e "$W/kh/waits/h1.hook" ]; then
  fail "wait: stopped while it reads" "a stamp was written"
else
  passed=$((passed + 1))
fi

# --- A subagent's call leaves the wait ---------------------------------------

# as_subagent PAYLOAD [AGENT_ID_JSON]: PAYLOAD as the harness sends it for a
# subagent's call.
as_subagent() {
  jq -c --argjson id "${2:-\"a51\"}" '. + {agent_id: $id, agent_type: "Explore"}' <<<"$1"
}
for VIA in socket pipe; do
  expect_wait "wait: a subagent's Read through a $VIA leaves it" "$(as_subagent "$(wpayload Read)")" stands
done
VIA=pipe
expect_wait "wait: a subagent's make leaves it" "$(as_subagent "$(wpayload Bash 'make')")" stands
expect_wait "wait: a subagent's koto next leaves it" "$(as_subagent "$(wpayload Bash 'koto next other')")" stands
expect_wait "wait: a subagent's 1 MB Write leaves it" "$(as_subagent "$BIG")" stands
expect_wait "wait: a null agent_id is a subagent's" "$(as_subagent "$(wpayload Read)" null)" stands
# The name anywhere but at the top level is the call's own text.
expect_wait "wait: agent_id in a tool's text ends it" "$(jq -cn '
  {session_id: "h1", tool_name: "Write", tool_input: {content: "{\"agent_id\":\"a51\"}"}}')" ends
expect_wait "wait: agent_id as a tool's own field ends it" "$(jq -cn '
  {session_id: "h1", tool_name: "Task", tool_input: {agent_id: "a51"}}')" ends
expect_wait "wait: agent_type alone ends it" "$(wpayload Read | jq -c '. + {agent_type: "Explore"}')" ends
# With no way to look, the call counts as the session's own.
expect_wait "wait: a subagent's Read ends it without jq" "$(as_subagent "$(wpayload Read)")" ends "$TMP/wnojq"
expect_wait "wait: agent_id in a cut-off payload ends it" '{"session_id":"h1","agent_id":"a51"' ends

# --- No flag: one file-system test, no koto and no jq ------------------------

# The hook closes its stderr, where the trace goes, and bash 3.2 can't send the
# trace anywhere else. So this copy leaves stderr open.
grep -vx 'exec 2>&-' "$WAIT_HOOK" >"$TMP/traced-hook.sh"
for tool in Read Edit; do
  W="$(mktemp -d "$TMP/w.XXXXXX")"
  rm -f "$TMP/stub-ran"
  printf '%s' "$(wpayload "$tool")" | env -i PATH="$TMP/wstub" HOME="$W" KOTO_HOME="$W/kh" \
    "$TMP/wbin/bash" -x "$TMP/traced-hook.sh" >"$TMP/wout" 2>"$TMP/trace"
  rc=$?
  tests="$(grep -c -- '-e ' "$TMP/trace")"
  if [ "$rc" -ne 0 ] || [ -s "$TMP/wout" ]; then
    fail "wait: no flag, $tool" "exit $rc or output"
  elif [ -e "$TMP/stub-ran" ]; then
    fail "wait: no flag, $tool" "koto or jq was started"
  elif [ "$tests" -ne 1 ]; then
    fail "wait: no flag, $tool" "$tests file tests in the trace, want 1"
  elif grep -qE '(^|[^a-z])(mkdir|koto wait)|: >|>.*\.hook' "$TMP/trace"; then
    fail "wait: no flag, $tool" "the trace shows another file-system step"
  elif [ -e "$W/kh" ]; then
    fail "wait: no flag, $tool" "the hook created files"
  else
    passed=$((passed + 1))
  fi
done
# A non-koto shell call with no flag starts neither, and nor does a
# subagent's.
for p in "$(wpayload Bash 'make')" "$(as_subagent "$(wpayload Bash 'make')")"; do
  W="$(mktemp -d "$TMP/w.XXXXXX")"
  rm -f "$TMP/stub-ran"
  run_wait_hook "$p" "$TMP/wstub"
  if [ "$rc" -eq 0 ] && [ ! -e "$TMP/stub-ran" ]; then passed=$((passed + 1)); else
    fail "wait: no flag, non-koto Bash" "exit $rc, or koto or jq was started"
  fi
done

# --- A harness id the hook won't use -----------------------------------------

for sid in '"a/b"' '"a b"' '""' '"../h1"' "\"$(printf 'h%.0s' $(seq 129))\"" '7' 'null'; do
  expect_wait "wait: bad harness id ${sid:0:20}" "$(wpayload Read '' "$sid")" stands
done
expect_wait "wait: no session_id" '{"tool_name":"Read","tool_input":{"file_path":"/x"}}' stands
expect_wait "wait: session_id only nested in a string" \
  "$(jq -cn '{tool_name:"Read",tool_input:{file_path:",\"session_id\":\"h1\""}}')" stands
expect_wait "wait: malformed payload" '{"session_id":"h1"' ends
expect_wait "wait: empty payload" '' stands
# A bad id writes no stamp either.
wait_home
run_wait_hook "$(wpayload Bash 'koto status wf' '"a/b"')"
others=0
for f in "$W/kh/waits"/*; do
  [ "$f" = "$W/kh/waits/h1" ] || others=$((others + 1))
done
if [ "$rc" -eq 0 ] && [ "$others" -eq 0 ]; then passed=$((passed + 1)); else
  fail "wait: bad id writes no stamp" "exit $rc, or $others files appeared beside the flag"
fi

# --- touch refused by the store guard ----------------------------------------

# The anchor's header is rewritten to record a cloud store, so this local
# koto refuses the touch as a store mismatch (exit 3). The hook still exits
# 0, and the flag is gone.
wait_home
st="$W/sessions/anchor-h1/koto-anchor-h1.state.jsonl"
{
  head -n 1 "$st" | jq -c '.origin.store = {kind: "cloud", base: "/h", bucket: "b"}'
  tail -n +2 "$st"
} >"$st.new" && mv "$st.new" "$st"
direct="$(env -i PATH="$TMP/wbin" HOME="$W" KOTO_HOME="$W/kh" KOTO_SESSIONS_BASE="$W/sessions" \
  "$TMP/wbin/koto" wait touch --harness-session nobody >/dev/null 2>&1; echo $?)"
: >"$W/kh/waits/h1"
env -i PATH="$TMP/wbin" HOME="$W" KOTO_HOME="$W/kh" KOTO_SESSIONS_BASE="$W/sessions" \
  "$TMP/wbin/koto" wait touch --harness-session h1 >/dev/null 2>&1
refused=$?
: >"$W/kh/waits/h1"
run_wait_hook "$(wpayload Read)"
if [ "$direct" -ne 0 ] || [ "$refused" -ne 3 ]; then
  fail "wait: touch refused" "touch exits $direct with no flag and $refused refused, want 0 and 3"
elif [ "$rc" -ne 0 ] || [ -n "$out" ]; then
  fail "wait: touch refused" "hook exit $rc, output '$out'; want 0 and nothing"
elif [ -e "$W/kh/waits/h1" ]; then
  fail "wait: touch refused" "the flag is still there"
else
  passed=$((passed + 1))
fi

# --- A koto next through the hook into a marked state -------------------------

# The hook runs before the call: with the flag up it ends the declared wait
# by `touch`, then the `koto next` (run here as the harness would, under
# KOTO_ANCHOR) enters a state carrying a `wait:` marker. The engine's record
# reads activity_hook: seen from the stamp the hook just wrote and raises the
# flag again, so the next call that isn't exempt ends it.
MARKED_DEF='---
name: wm
version: "1.0"
initial_state: start
states:
  start:
    accepts:
      go:
        type: enum
        values: [wait]
        required: true
    transitions:
      - target: await_owner
        when:
          go: wait
  await_owner:
    wait:
      - kind: event
        event: the owner says go
    accepts:
      verdict:
        type: enum
        values: [finish]
        required: true
    transitions:
      - target: done
        when:
          verdict: finish
  done:
    terminal: true
---

## start

Start.

## await_owner

Wait for the owner.

## done

Done.
'
wait_home noset
printf '%s' "$MARKED_DEF" | wk init wm --from-stdin >/dev/null
env -i PATH="$TMP/wbin" HOME="$W" KOTO_HOME="$W/kh" KOTO_SESSIONS_BASE="$W/sessions" \
  KOTO_ANCHOR=anchor-h1 "$TMP/wbin/koto" wait set wm --items @"$W/items.json" >/dev/null
NEXT_CMD="koto next wm --with-data '{\"go\":\"wait\"}'"
run_wait_hook "$(wpayload Bash "$NEXT_CMD")"
older="$(wk wait show wm --format v1 | jq -r '.wait.ended_reason')"
env -i PATH="$TMP/wbin" HOME="$W" KOTO_HOME="$W/kh" KOTO_SESSIONS_BASE="$W/sessions" \
  KOTO_ANCHOR=anchor-h1 "$TMP/wbin/koto" next wm --with-data '{"go":"wait"}' >/dev/null
marked="$(wk wait show --harness-session h1 --format v1 |
  jq -c '[.session, .wait.source.state, .wait.activity_hook, .wait.ended_reason]')"
if [ "$rc" -ne 0 ] || [ -n "$out" ]; then
  fail "wait: koto next into a marked state" "hook exit $rc, output '$out'"
elif [ "$older" != activity ]; then
  fail "wait: koto next into a marked state" "the declared wait ended '$older', want activity"
elif [ "$marked" != '["wm","await_owner","seen",null]' ]; then
  fail "wait: koto next into a marked state" "the state's wait reads $marked"
elif [ ! -e "$W/kh/waits/h1" ]; then
  fail "wait: koto next into a marked state" "the flag is not up after the record"
else
  passed=$((passed + 1))
fi
run_wait_hook "$(wpayload Read)"
reason="$(wk wait show wm --format v1 | jq -r '.wait.ended_reason')"
if [ "$rc" -ne 0 ] || [ "$reason" != activity ] || [ -e "$W/kh/waits/h1" ]; then
  fail "wait: a Read ends the marked state's wait" "exit $rc, ended_reason $reason"
else
  passed=$((passed + 1))
fi

# --- The question tool's name stays out of koto's wait code ------------------

# koto's answer verification (src/decisions/prompt.rs) reads the question
# tool's prompts from a transcript and names it there; the wait exemption is
# the hook's alone, so no wait code may name it.
if grep -rq 'AskUserQuestion' "$ROOT/src/cli/wait.rs" "$ROOT/src/waits" \
  "$ROOT/koto-session-reader/src/waits.rs" "$ROOT/src/cli/store_guard.rs"; then
  fail "wait: question tool name" "AskUserQuestion appears in koto's wait code"
else
  passed=$((passed + 1))
fi

echo "$NAME: $passed passed, $failures failed"
[ "$failures" -eq 0 ]
