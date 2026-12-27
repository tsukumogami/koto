#!/usr/bin/env bash
# Checks on four older releases that koto asks no classifier use that names a
# stability level (DESIGN-usage-stability-levels.md). The releases between
# them aren't run.
#
#   KOTO_FLOOR_BIN=/abs/path/to/an/older/koto \
#   KOTO_NEW_BIN=/abs/path/to/target/release/koto \
#     test/compat/classifier-stability.sh [--self-test]
#
# KOTO_FLOOR_BIN is one of the releases in FLOOR_VERSIONS; the script asks it
# which one it is. Every koto runs with a throwaway home, an invented key and
# the address of the loopback stub (decider_stub.py). The stub logs each POST
# before it answers, a refused one too, so its log decides whether anything
# was asked. It answers a question with its first value and a
# criterion with "fail", both at 0.95.
#
# For every release, on KOTO_DECIDER=auto:
#   - a template with a level on a question and one with a level on a
#     criterion, for both levels, send no request. 0.13.0, 0.59.1 and 0.63.0
#     refuse a question with an error naming `stability`; 0.12.2 drops the
#     block, compiles the template to the same path as without it, and lets
#     the agent answer. 0.59.1 and 0.63.0 refuse a criterion the same way.
#     0.12.2 and 0.13.0 have no decider-check gate and refuse any template
#     with one: 0.12.2 names the gate's type, 0.13.0 its key `criteria`.
#   - a question without a level gets one request from 0.13.0, 0.59.1 and
#     0.63.0, and none from 0.12.2, which doesn't know the setting.
#
# For 0.59.1 and 0.63.0, on KOTO_DECIDER=auto and on shadow, with sessions
# this branch's koto started:
#   - levelled.md, whose four uses all name a level, reaches its end by the
#     agent's answers alone: no request and no decider event in the log.
#   - mixed.md has unnamed uses beside those with a level. Two requests are
#     sent, each holding the unnamed use alone. On auto their answers act, on
#     shadow they're only recorded.
#   - a session waiting at a failed stable check passes it with no request,
#     whether the check's command succeeds or fails.
#   - `koto status` reports the state this branch's koto reports, before and
#     after this branch's koto asked a stable question.
#
# Two more controls keep an empty log from meaning a stub nobody reaches: this
# branch's koto sends one request for the stable question with only a key set,
# and a request with a wrong key is logged as refused. For 0.12.2 they are the
# only ones; there the equal compile results show that the block is gone.
#
# COMPAT_MUTATION breaks things on purpose, to show the checks bite. See
# mutations() for the list and for the message each has to end in. The two
# mutations question-level and criterion-level change what the older koto gets
# and what the last check reads.
# --self-test runs the script clean, then once per mutation, and passes only
# if the clean run passes and every mutated run fails with its message.
#
# Needs bash, jq, python3 and mikefarah yq v4. Runs on Linux and macOS.
set -euo pipefail

# The caller's koto settings win over a scratch HOME and could point koto at
# a real bucket. tests/script_koto_env.rs keeps this before the first koto run.
for name in KOTO_HOME $(compgen -v KOTO_SESSION_); do unset "$name"; done

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
FIXTURES="$SCRIPT_DIR/fixtures-classifier-stability"
STUB="$SCRIPT_DIR/decider_stub.py"
FLOOR_VERSIONS="0.12.2 0.13.0 0.59.1 0.63.0"
# Invented keys for the loopback stub. Not secrets.
KEY="invented-key-for-the-stub"
WRONG_KEY="another-invented-key"
# Stands in the texts of every use with a level in levelled.md and mixed.md.
MARKER="zq-levelled"
SCRATCH=""

# hide TEXT: TEXT without this machine's paths.
hide() {
  local text="$1"
  [ -z "$SCRATCH" ] || text="${text//"$SCRATCH"/<scratch>}"
  text="${text//"$SCRIPT_DIR"/<compat>}"
  [ -z "${KOTO_FLOOR_BIN:-}" ] || text="${text//"$KOTO_FLOOR_BIN"/<older koto>}"
  [ -z "${KOTO_NEW_BIN:-}" ] || text="${text//"$KOTO_NEW_BIN"/<new koto>}"
  [ -z "${HOME:-}" ] || text="${text//"$HOME"/<home>}"
  printf '%s\n' "$text"
}

fail() {
  hide "FAIL: $*" >&2
  exit 1
}

pass() {
  hide "PASS: $*"
}

# --- inputs and tools --------------------------------------------------------

[ $# -eq 0 ] || [ "$*" = "--self-test" ] || fail "usage: classifier-stability.sh [--self-test]"

for var in KOTO_FLOOR_BIN KOTO_NEW_BIN; do
  path="${!var:-}"
  [ -n "$path" ] || fail "$var is not set"
  case "$path" in
    /*) ;;
    *) fail "$var must be an absolute path" ;;
  esac
  [ -x "$path" ] || fail "$var is not an executable file"
done
[ "$KOTO_FLOOR_BIN" != "$KOTO_NEW_BIN" ] || fail "KOTO_FLOOR_BIN and KOTO_NEW_BIN are the same file"

for tool in jq python3 yq; do
  command -v "$tool" >/dev/null 2>&1 || fail "$tool is not on PATH"
done
yq_version="$(yq --version 2>&1 || true)"
case "$yq_version" in
  *mikefarah*" version v4."*) ;;
  *) fail "yq check: need mikefarah yq v4, got '$yq_version'" ;;
esac

new_version="$("$KOTO_NEW_BIN" version 2>&1)" || fail "new version: koto version failed"
floor_version="$("$KOTO_FLOOR_BIN" version 2>&1)" || fail "floor version: koto version failed"
FLOOR=""
for version in $FLOOR_VERSIONS; do
  case "$floor_version" in
    "koto $version "* | "koto $version") FLOOR="$version" ;;
  esac
done
[ -n "$FLOOR" ] || fail "floor version: expected one of $FLOOR_VERSIONS, got '$floor_version'"

# What each release does; the checks below hold the binary to it.
#   QUESTION   refused, or dropped with the rest of the block
#   CRITERION  the words its refusal has to hold
#   KNOWS      whether it knows KOTO_DECIDER
#   CONTINUES  whether it runs decider checks and gets the newer sessions
case "$FLOOR" in
  0.12.2) QUESTION=dropped CRITERION="unsupported gate type" KNOWS=no CONTINUES=no ;;
  0.13.0) QUESTION=refused CRITERION='unknown key "criteria"' KNOWS=yes CONTINUES=no ;;
  *) QUESTION=refused CRITERION="stability" KNOWS=yes CONTINUES=yes ;;
esac

# --- self-test ---------------------------------------------------------------

# "mutation|message its run has to fail with", for the release at hand. A
# release that refuses a template with or without the level can't tell the
# two apart, so there the last check, on this branch's koto, has to.
mutations() {
  local levels="names no level"
  if [ "$QUESTION" = refused ]; then
    echo "question-level|question-stable: compiled"
  else
    echo "question-level|question-stable $levels"
  fi
  if [ "$CRITERION" = stability ]; then
    echo "criterion-level|check-stable: compiled"
  else
    echo "criterion-level|check-stable $levels"
  fi
  if [ "$KNOWS" = yes ]; then
    echo "stub-unreached|unnamed question: expected 1 request, the stub logged 0"
  else
    echo "stub-unreached|new koto, stable question: expected 1 request, the stub logged 0"
  fi
  echo "stub-silent-refusal|wrong key: the stub logged no refused request"
  if [ "$CONTINUES" = yes ]; then
    echo 'session-question-level|asked a use that names a level: ["verdict"]'
    echo 'session-criterion-level|asked a use that names a level: ["reasons"]'
    echo 'mixed-question-level|asked a use that names a level: ["size","urgency"]'
    echo 'mixed-criterion-level|asked a use that names a level: ["reasons"]'
  fi
}

if [ "${1:-}" = "--self-test" ]; then
  echo "== self-test on koto $FLOOR: clean run (must pass)"
  if ! out="$(env -u COMPAT_MUTATION bash "${BASH_SOURCE[0]}" 2>&1)"; then
    printf '%s\n' "$out" >&2
    fail "self-test: the clean run failed"
  fi
  pass "self-test: clean run passed"
  while IFS='|' read -r mutation message; do
    echo "== self-test on koto $FLOOR: COMPAT_MUTATION=$mutation (must fail)"
    if out="$(COMPAT_MUTATION="$mutation" bash "${BASH_SOURCE[0]}" 2>&1 </dev/null)"; then
      fail "self-test: mutation '$mutation' did not make the script fail"
    fi
    last="$(printf '%s\n' "$out" | tail -n 1)"
    case "$last" in
      "FAIL: "*"$message"*) pass "self-test: '$mutation' was caught: ${last#FAIL: }" ;;
      *) fail "self-test: '$mutation' failed with another message than '$message': $last" ;;
    esac
  done < <(mutations)
  pass "self-test on koto $FLOOR: every mutation was caught"
  exit 0
fi

MUTATION="${COMPAT_MUTATION:-}"
if [ -n "$MUTATION" ]; then
  grep -qxF "$MUTATION" < <(mutations | cut -d'|' -f1) \
    || fail "unknown COMPAT_MUTATION '$MUTATION' for koto $FLOOR"
  echo "MUTATION: $MUTATION"
fi
echo "older koto: $floor_version"
echo "new koto: $new_version"

# --- scratch space and the stub ----------------------------------------------

SCRATCH="$(mktemp -d "${TMPDIR:-/tmp}/koto-compat-levels.XXXXXX")"
STUB_PID=""
cleanup() {
  if [ -n "$STUB_PID" ]; then
    kill "$STUB_PID" 2>/dev/null || true
    wait "$STUB_PID" 2>/dev/null || true
  fi
  rm -rf "$SCRATCH"
}
trap cleanup EXIT
HOME_DIR="$SCRATCH/home"
WORK_DIR="$SCRATCH/work"
TPL_DIR="$SCRATCH/templates"
REQUESTS="$SCRATCH/requests.jsonl"
mkdir -p "$HOME_DIR" "$WORK_DIR" "$TPL_DIR"
: >"$REQUESTS"

python3 "$STUB" --port-file "$SCRATCH/port" --key "$KEY" --log "$REQUESTS" --choice fail \
  >"$SCRATCH/stub.out" 2>&1 &
STUB_PID=$!
i=0
while [ ! -s "$SCRATCH/port" ]; do
  kill -0 "$STUB_PID" 2>/dev/null || fail "stub: exited early: $(cat "$SCRATCH/stub.out")"
  i=$((i + 1))
  [ "$i" -le 100 ] || fail "stub: no port after 10 seconds"
  sleep 0.1
done
ENDPOINT="http://127.0.0.1:$(cat "$SCRATCH/port")/v1/systemone"
if [ "$MUTATION" = stub-unreached ]; then
  # The discard port, where nothing listens.
  ENDPOINT="http://127.0.0.1:9/v1/systemone"
fi

# koto_in [VAR=value...] BIN ARGS...: run BIN in the work directory with
# nothing of the caller's environment but PATH, so no setting, proxy or
# credential reaches it. The session id is fixed and invented; koto wants one
# for an override.
koto_in() {
  (cd "$WORK_DIR" && env -i PATH="$PATH" HOME="$HOME_DIR" TMPDIR="$SCRATCH" \
    CLAUDE_CODE_SESSION_ID=0f0e0d0c-1111-4222-8333-444455556666 \
    KOTO_DECIDER_API_KEY="$KEY" KOTO_DECIDER_ENDPOINT="$ENDPOINT" "$@")
}
# This branch's koto with only a key and the address: the default setting.
new_koto() { koto_in "$KOTO_NEW_BIN" "$@"; }
# The older koto on its old setting, $MODE.
MODE=auto
floor_koto() { koto_in KOTO_DECIDER="$MODE" "$KOTO_FLOOR_BIN" "$@"; }

# --- requests ----------------------------------------------------------------

forget_requests() { : >"$REQUESTS"; }

# expect_requests LABEL N: the stub logged N requests since the last
# forget_requests, refused ones included.
expect_requests() {
  local label="$1" want="$2" got noun=requests
  got="$(wc -l <"$REQUESTS" | tr -d ' ')"
  [ "$want" -ne 1 ] || noun=request
  [ "$got" = "$want" ] \
    || fail "$label: expected $want $noun, the stub logged $got: $(jq -c '[.status, .questions]' "$REQUESTS" | tr '\n' ' ')"
  pass "$label: $got $noun, refused ones included"
}

# expect_asked LABEL NAME...: each logged request was answered and its body
# holds one question, those of NAME in this order, and no text of a use with
# a level.
expect_asked() {
  local label="$1" want got
  shift
  want="$(printf '%s\n' "$@")"
  if ! jq -e -s 'all(.[]; .status == 200)' "$REQUESTS" >/dev/null; then
    fail "$label: a request was refused: $(jq -c '[.status, .questions]' "$REQUESTS" | tr '\n' ' ')"
  fi
  got="$(jq -r '.body | fromjson | .questions | keys | join(",")' "$REQUESTS")" \
    || fail "$label: a request's body can't be read"
  if grep -qF "$MARKER" "$REQUESTS" || [ "$got" != "${got//,/}" ]; then
    fail "$label: a request holds more than the one use: $(printf '%s' "$got" | tr '\n' ' ')"
  fi
  [ "$got" = "$want" ] || fail "$label: expected requests for '$*', got '$(printf '%s' "$got" | tr '\n' ' ')'"
  pass "$label: each request holds one use alone: $(printf '%s' "$got" | tr '\n' ' ')"
}

# --- sessions ----------------------------------------------------------------

# marked: the question names of each logged request that holds the text of a
# use with a level, one line per request.
marked() {
  jq -c --arg marker "$MARKER" 'select(.body | contains($marker)) | .questions' "$REQUESTS"
}

LAST=""
# reaches LABEL STATE floor|new next|status ARGS...: the call succeeds,
# reports STATE and, by the older koto, asks no use of levelled.md or
# mixed.md that names a level. Its output stays in LAST.
reaches() {
  local label="$1" want="$2" who="$3" verb="$4" got key=.state before after
  shift 4
  [ "$verb" = next ] && set -- "$@" --no-cleanup
  [ "$verb" = status ] && key=.current_state
  before="$(marked)"
  LAST="$("${who}_koto" "$verb" "$@" 2>"$SCRATCH/err")" \
    || fail "$label: koto $verb exited non-zero: $LAST $(cat "$SCRATCH/err")"
  after="$(marked)"
  if [ "$who" = floor ] && [ "$before" != "$after" ]; then
    fail "$label: koto $FLOOR asked a use that names a level: $(printf '%s\n' "$after" | tail -n 1)"
  fi
  got="$(printf '%s' "$LAST" | jq -er "$key")" || fail "$label: koto $verb printed no state: $LAST"
  if [ "$verb" = next ]; then
    printf '%s' "$LAST" | jq -e '.error == null' >/dev/null || fail "$label: koto next returned an error: $LAST"
  fi
  [ "$got" = "$want" ] || fail "$label: expected state '$want', got '$got': $LAST"
  pass "$label: koto $verb -> $got"
}

# start SESSION TEMPLATE: this branch's koto starts the session.
start() {
  local out
  out="$(new_koto init "$1" --template "$TPL_DIR/$2.md" 2>&1)" || fail "$1: the new koto's init failed: $out"
}

log_of() {
  local log
  log="$(find "$HOME_DIR" "$WORK_DIR" -name "koto-$1.state.jsonl" -type f | head -n 1)"
  [ -n "$log" ] || fail "$1: no session log was written"
  printf '%s\n' "$log"
}

# events SESSION FILTER: how many events of the session's log match.
events() {
  local log
  log="$(log_of "$1")"
  jq -s "[.[] | select(.type?) | select($2)] | length" "$log"
}

# expect_events LABEL SESSION N FILTER WHAT
expect_events() {
  local got
  got="$(events "$2" "$4")" || fail "$1: the filter for '$5' did not run"
  [ "$got" = "$3" ] || fail "$1: expected $3 of '$5' in the log, found $got"
  pass "$1: the log holds $got of '$5'"
}

# Anything a classifier leaves in a log: its evidence and its own events.
BY_CLASSIFIER='.payload.source? == "decider" or (.type | startswith("decider_"))'

# --- templates ---------------------------------------------------------------

# edited SOURCE NAME PROGRAM: a copy of the fixture, changed by yq.
edited() {
  yq --front-matter=process "$3" "$FIXTURES/$1.md" >"$TPL_DIR/$2.md" || fail "yq: could not write $2"
}
QUESTION_AT=.states.review.accepts.verdict.decider
CRITERION_AT=.states.work.gates.comments.criteria.reasons

edited question question-stable .
edited question question-experimental "$QUESTION_AT.stability = \"experimental\""
edited question question-unnamed "del($QUESTION_AT.stability)"
edited question question-stripped "del($QUESTION_AT)"
edited check check-stable .
edited check check-experimental "$CRITERION_AT.stability = \"experimental\""
edited levelled levelled .
edited mixed mixed .

case "$MUTATION" in
  question-level) edited question question-stable "del($QUESTION_AT.stability)" ;;
  criterion-level) edited check check-stable "del($CRITERION_AT.stability)" ;;
  session-question-level) edited levelled levelled "del($QUESTION_AT.stability)" ;;
  session-criterion-level) edited levelled levelled "del($CRITERION_AT.stability)" ;;
  mixed-question-level) edited mixed mixed "del(.states.scope.accepts.size.decider.stability)" ;;
  mixed-criterion-level) edited mixed mixed "del($CRITERION_AT.stability)" ;;
esac

# --- the older koto gets a template with a level -----------------------------

# expect_words LABEL WORDS: what koto printed to $SCRATCH/out holds WORDS. The
# scratch path is taken out first, since a folder's name could hold them. koto
# prints an error as a JSON string, where a quote is escaped.
expect_words() {
  local out
  out="$(cat "$SCRATCH/out")"
  out="${out//"$SCRATCH"/}"
  case "${out//\\\"/\"}" in
    *"$2"*) ;;
    *) fail "$1: refused without naming '$2': $out" ;;
  esac
}

# refused NAME WORDS: the older koto won't compile it or start a session on
# it, says WORDS both times, and sends nothing.
refused() {
  local name="$1" words="$2" out
  forget_requests
  if floor_koto template compile "$TPL_DIR/$name.md" >"$SCRATCH/out" 2>&1; then
    fail "$name: compiled, expected a refusal naming '$words'"
  fi
  expect_words "$name" "$words"
  out="$(cat "$SCRATCH/out")"
  if floor_koto init "refused-$name" --template "$TPL_DIR/$name.md" >"$SCRATCH/out" 2>&1; then
    fail "$name: koto init started a session on it"
  fi
  expect_words "$name, koto init" "$words"
  pass "$name: koto $FLOOR refuses it, koto init too: $out"
  expect_requests "$name" 0
}

# dropped NAME: the older koto compiles it to the same path as the template
# without the block, sends nothing, and the agent answers.
dropped() {
  local name="$1" with without session="dropped-$1" out
  forget_requests
  with="$(floor_koto template compile "$TPL_DIR/$name.md" 2>"$SCRATCH/err")" || fail "$name: refused, expected the block dropped: $(cat "$SCRATCH/err")"
  without="$(floor_koto template compile "$TPL_DIR/question-stripped.md" 2>"$SCRATCH/err")" \
    || fail "$name: the template without the block doesn't compile: $(cat "$SCRATCH/err")"
  [ -n "$with" ] && [ "$with" = "$without" ] \
    || fail "$name: compiled to '$with', without the block to '$without'"
  pass "$name: koto $FLOOR compiles it to the same result as without the block"
  out="$(floor_koto init "$session" --template "$TPL_DIR/$name.md" 2>&1)" || fail "$name: koto init failed: $out"
  reaches "$name, before the agent answers" review floor next "$session"
  reaches "$name, the agent answers" wrap floor next "$session" --with-data '{"verdict":"proceed"}'
  reaches "$name, the agent closes" 'done' floor next "$session" --with-data '{"closed":true}'
  expect_requests "$name" 0
}

for level in stable experimental; do
  if [ "$QUESTION" = refused ]; then
    refused "question-$level" stability
  else
    dropped "question-$level"
  fi
  refused "check-$level" "$CRITERION"
done

# --- controls ----------------------------------------------------------------

forget_requests
out="$(floor_koto init unnamed --template "$TPL_DIR/question-unnamed.md" 2>&1)" \
  || fail "unnamed question: koto init failed: $out"
reaches "unnamed question" review floor next unnamed
if [ "$KNOWS" = yes ]; then
  expect_requests "unnamed question" 1
  expect_asked "unnamed question" verdict
else
  expect_requests "unnamed question" 0
fi

forget_requests
# A copy of its own: the mutation question-level takes the level off
# question-stable, and that has to show in the last check, not here.
edited question control .
start control control
out="$(new_koto next control --no-cleanup 2>"$SCRATCH/err")" \
  || fail "new koto, stable question: koto next exited non-zero: $out $(cat "$SCRATCH/err")"
expect_requests "new koto, stable question" 1
expect_asked "new koto, stable question" verdict
reaches "new koto, stable question, its answer acts" wrap new status control

forget_requests
start wrong-key control
if [ "$MUTATION" = stub-silent-refusal ]; then
  echo "MUTATION: dropping what the stub logs for a refused request"
fi
out="$(koto_in KOTO_DECIDER_API_KEY="$WRONG_KEY" "$KOTO_NEW_BIN" next wrong-key --no-cleanup 2>"$SCRATCH/err")" \
  || fail "wrong key: koto next exited non-zero: $out $(cat "$SCRATCH/err")"
[ "$MUTATION" != stub-silent-refusal ] || forget_requests
n="$(jq -s '[.[] | select(.status == 401)] | length' "$REQUESTS")"
[ "$n" -ge 1 ] || fail "wrong key: the stub logged no refused request"
[ "$(printf '%s' "$out" | jq -r '.state')" = review ] || fail "wrong key: the run went on without an answer: $out"
pass "wrong key: the stub logged $n refused request(s), and the agent still has to answer"

# --- the older koto continues sessions of this branch's koto -----------------

if [ "$CONTINUES" = yes ]; then
  for MODE in auto shadow; do
    echo "== koto $FLOOR on KOTO_DECIDER=$MODE"

    # Every use names a level: nothing is asked, the agent does it all.
    printf '// add a and b\n' >"$WORK_DIR/slice.txt"
    s="levelled-$MODE"
    forget_requests
    start "$s" levelled
    reaches "$s, new koto before" review new status "$s"
    reaches "$s, older koto before" review floor status "$s"
    reaches "$s, stable question" review floor next "$s"
    reaches "$s, the agent answers, experimental question" scope floor next "$s" --with-data '{"verdict":"proceed"}'
    reaches "$s, the agent answers, past the check" wrap floor next "$s" --with-data '{"size":"small"}'
    reaches "$s, the agent closes" 'done' floor next "$s" --with-data '{"closed":true}'
    expect_requests "$s" 0
    expect_events "$s" "$s" 0 "$BY_CLASSIFIER" "classifier evidence or events"
    reaches "$s, new koto after" 'done' new status "$s"

    # Unnamed uses beside those with a level.
    s="mixed-$MODE"
    forget_requests
    start "$s" mixed
    if [ "$MODE" = auto ]; then
      # The unnamed answer routes past scope; the unnamed fail blocks work.
      reaches "$s, the unnamed answer acts, the unnamed fail blocks" work floor next "$s"
      printf '%s' "$LAST" | jq -e '[.blocking_conditions[] | select(.name == "comments" and .status == "failed")] | length == 1' >/dev/null \
        || fail "$s: the unnamed criterion's fail doesn't block: $LAST"
      out="$(floor_koto overrides record "$s" --gate comments --rationale "compat: the comment is fine" 2>&1)" \
        || fail "$s: the override failed: $out"
      reaches "$s, the agent overrides the check" wrap floor next "$s"
    else
      reaches "$s, the unnamed answer is only recorded" scope floor next "$s"
      reaches "$s, the agent answers, the unnamed fail is only recorded" wrap floor next "$s" \
        --with-data '{"urgency":"high","size":"small"}'
    fi
    reaches "$s, the agent closes" 'done' floor next "$s" --with-data '{"closed":true}'
    expect_requests "$s" 2
    expect_asked "$s" urgency links
    applied=0
    [ "$MODE" = shadow ] || applied=1
    expect_events "$s" "$s" "$applied" \
      '.payload.source? == "decider" and .payload.fields == {"urgency": "high"}' "classifier evidence for urgency"
    expect_events "$s" "$s" "$applied" '.payload.source? == "decider"' "classifier evidence"
    expect_events "$s" "$s" 1 '.type == "decider_consulted"' "decider_consulted"
    expect_events "$s" "$s" 1 '.type == "decider_checked" and .payload.rule_id == "links" and .payload.outcome == "fail"' "decider_checked for links"
    expect_events "$s" "$s" 1 '.type == "decider_checked"' "decider_checked"

    # This branch's koto asks the stable question, stops at the stable check
    # on a fail, and hands over. The check's command then succeeds or fails.
    for command in succeeds fails; do
      printf '// add a and b\n' >"$WORK_DIR/slice.txt"
      s="waiting-$MODE-$command"
      start "$s" levelled
      reaches "$s, new koto asks the stable question" scope new next "$s"
      expect_events "$s" "$s" 1 '.payload.source? == "decider"' "classifier evidence of the new koto"
      reaches "$s, older koto reads it" scope floor status "$s"
      reaches "$s, new koto stops at the stable check" work new next "$s" --with-data '{"size":"small"}'
      printf '%s' "$LAST" | jq -e '[.blocking_conditions[] | select(.name == "comments" and .status == "failed")] | length == 1' >/dev/null \
        || fail "$s: the stable criterion's fail doesn't block the new koto: $LAST"
      reaches "$s, new koto before" work new status "$s"
      reaches "$s, older koto before" work floor status "$s"
      before="$(events "$s" "$BY_CLASSIFIER")"
      [ "$command" = succeeds ] || rm "$WORK_DIR/slice.txt"
      forget_requests
      reaches "$s, older koto passes the check" wrap floor next "$s"
      reaches "$s, new koto after" wrap new status "$s"
      reaches "$s, the agent closes" 'done' floor next "$s" --with-data '{"closed":true}'
      expect_requests "$s" 0
      expect_events "$s" "$s" "$before" "$BY_CLASSIFIER" "classifier evidence or events, all from before"
    done
  done
fi

# --- the templates did name a level ------------------------------------------

# A template that lost its level would pass on a release that refuses it for
# another reason or ignores the block, so this branch's koto says whether
# each one had it.
for kind in question check; do
  for level in stable experimental; do
    name="$kind-$level"
    compiled="$(new_koto template compile "$TPL_DIR/$name.md" 2>/dev/null)" || compiled=""
    if [ "$kind" = question ]; then
      at=".states.review.accepts.verdict.classifier.stability"
    else
      at=".states.work.gates.comments.decider_check.levelled[0].stability"
    fi
    [ -f "$compiled" ] && [ "$(jq -r "$at" "$compiled")" = "$level" ] \
      || fail "$name names no level that the new koto knows"
  done
done
pass "the new koto finds the level in each template koto $FLOOR was given"

pass "all checks passed on koto $FLOOR"
