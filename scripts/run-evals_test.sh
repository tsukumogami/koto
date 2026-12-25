#!/usr/bin/env bash
# run-evals_test.sh - tests for scripts/run-evals.sh and its session classifier.
#
# Makes no model calls: a stub `claude` goes first on PATH and plays a nested
# session, and RUN_EVALS_PLUGINS_DIR aims the runner at a throwaway suite. The
# stub records how it was started and, per skill, writes the transcript and
# grades that one kind of session would leave. STUB_MODES maps skill to kind:
#   pass       executes, grades every eval, all assertions pass
#   fail       executes, grades every eval, one assertion fails
#   none       executes (its commands run), grades nothing
#   partial    executes, grades only the first eval
#   empty      executes, writes grading.json files with no expectations
#   plan       starts in plan mode, writes only its plan file, grades nothing
#   denied     every command it tries is denied, grades nothing
#   silent     leaves an empty transcript and grades nothing
#   stray      grades the first eval and a directory no eval defines
#   errored    runs a command, then ends in an error result, grading nothing
# Every kind that runs commands and ends without an error leaves an output file
# for both agents of each eval, graded or not; only stray leaves none for the
# second. STUB_NO_OUTPUT and STUB_EMPTY_OUTPUT name, as <skill>/<eval>/<side>,
# the one that leaves no file, or an empty one.
# STUB_RUN names a script the stub runs the way a session runs a command: with
# the environment it was started in, then, with STUB_SETTINGS=1, the env block of
# the checkout's settings file, then the one of --settings on top. That order is
# copied from what is known of Claude Code; nothing here proves it.
# A stand-in koto goes on PATH beside the stub, so no real koto can start.
#
# Usage: scripts/run-evals_test.sh

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
# The runner makes its temporary folders in here, so a kept one goes away too.
mkdir "$WORK/tmp"
export TMPDIR="$WORK/tmp"
# The runner's defaults are under test, so a caller's settings must not leak in;
# the cases that set one do it themselves.
unset EVAL_MODEL EVAL_MAX_AGENTS EVAL_EXTRA_INSTRUCTIONS EVAL_KEEP_SCRATCH CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS

pass=0
fail=0
ok() { pass=$((pass + 1)); echo "ok   $1"; }
not_ok() { fail=$((fail + 1)); echo "FAIL $1"; [ -n "${2:-}" ] && echo "$2" | sed 's/^/     /'; }

# --- the stub claude ---------------------------------------------------------
mkdir -p "$WORK/bin"
cat >"$WORK/bin/claude" <<'STUB'
#!/usr/bin/env python3
import json, os, re, subprocess, sys

args = sys.argv[1:]
prompt = args[args.index("-p") + 1] if "-p" in args else ""
skill = re.search(r"for the (\S+) skill", prompt).group(1)
iter_dir = re.search(r"The eval workspace is prepared at: (\S+)", prompt).group(1)
modes = dict(p.split(":") for p in os.environ.get("STUB_MODES", "").split(",") if p)
mode = modes.get(skill, "pass")

with open(os.environ["STUB_LOG"], "a") as log:
    log.write(json.dumps({"skill": skill, "argv": args, "cwd": os.getcwd(),
                          "tmpdir": os.environ.get("TMPDIR"),
                          "max_agents": os.environ.get("CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS"),
                          "koto_home": os.environ.get("KOTO_HOME"),
                          "koto_home_exists": os.path.isdir(os.environ.get("KOTO_HOME", "")),
                          "koto_session_names": sorted(n for n in os.environ if n.startswith("KOTO_SESSION")),
                          "home": os.environ.get("HOME"),
                          "callers_names": sorted(n for n, v in os.environ.items() if "callers-value" in v),
                          "tmpdir_exists": os.path.isdir(os.environ.get("TMPDIR", ""))}) + "\n")

if os.environ.get("STUB_RUN"):
    env = dict(os.environ)
    if os.environ.get("STUB_SETTINGS") == "1":
        with open(os.path.join(".claude", "settings.json")) as f:
            env.update(json.load(f)["env"])
    if "--settings" in args:
        env.update(json.loads(args[args.index("--settings") + 1])["env"])
    subprocess.run(["bash", os.environ["STUB_RUN"]], env=env, stdout=sys.stderr)

def emit(event):
    print(json.dumps(event))

if mode == "silent":
    sys.exit(1)

requested = args[args.index("--permission-mode") + 1] if "--permission-mode" in args else "default"
emit({"type": "system", "subtype": "init", "permissionMode": "plan" if mode == "plan" else requested})

def call(n, name, denied=False, error=False):
    emit({"type": "assistant", "message": {"content": [
        {"type": "tool_use", "id": f"t{n}", "name": name, "input": {}}]}})
    if denied:
        emit({"type": "system", "subtype": "permission_denied", "tool_use_id": f"t{n}"})
        emit({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": f"t{n}",
              "is_error": True, "content": "This command requires approval"}]}})
    else:
        emit({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": f"t{n}",
              "is_error": error, "content": "exit 1" if error else "done"}]}})

if mode == "plan":
    call(1, "Bash")    # a read-only look around, which plan mode allows
    call(2, "Write")   # its own plan file
    emit({"type": "result", "subtype": "success", "result": "Plan mode is on, so I haven't run anything yet."})
    sys.exit(0)
if mode == "denied":
    call(1, "Bash", denied=True)
    call(2, "Write", denied=True)
    emit({"type": "result", "subtype": "success", "result": "I could not run anything.",
          "permission_denials": [{"tool_use_id": "t1"}, {"tool_use_id": "t2"}]})
    sys.exit(0)

if mode == "errored":
    call(1, "Bash")
    emit({"type": "result", "subtype": "success", "is_error": True,
          "result": "You've hit your spend limit"})
    sys.exit(1)

call(1, "Bash", error=(mode == "none"))
evals = sorted(d for d in os.listdir(iter_dir) if os.path.isdir(os.path.join(iter_dir, d)))
if mode == "stray":
    # Grades only the first eval, plus a directory no eval defines.
    os.makedirs(os.path.join(iter_dir, "stray-rerun", "with_skill", "outputs"))
    evals = [evals[0], "stray-rerun"]
    mode = "pass"
for i, name in enumerate(evals):
    base = os.path.join(iter_dir, name)
    for side in ("with_skill", "without_skill"):
        agent = f"{skill}/{name}/{side}"
        if agent == os.environ.get("STUB_NO_OUTPUT"):
            continue
        with open(os.path.join(base, side, "outputs", "out.md"), "w") as f:
            f.write("" if agent == os.environ.get("STUB_EMPTY_OUTPUT") else "output\n")
    if mode == "none" or (mode == "partial" and i > 0):
        continue
    exps = [] if mode == "empty" else [
        {"text": "does the thing", "passed": not (mode == "fail" and i == 0), "evidence": "stub"}]
    with open(os.path.join(base, "with_skill", "grading.json"), "w") as f:
        json.dump({"expectations": exps}, f)
emit({"type": "result", "subtype": "success", "result": f"stub session for {skill} ({mode}) done"})
STUB
chmod +x "$WORK/bin/claude"

# The stand-in koto writes down what it was started with, in files whose names
# start with $REC, and exits 7.
REC="$WORK/koto-was-given"
cat >"$WORK/bin/koto" <<STANDIN
#!/bin/sh
echo started >>"$REC.starts"
for arg in "\$@"; do printf '[%s]' "\$arg"; done >"$REC.args"
cat >"$REC.stdin"
printf '%s' "\${FLEET_EVENT_SINK-unset}" >"$REC.sink"
exit 7
STANDIN
chmod +x "$WORK/bin/koto"

# --- a throwaway suite --------------------------------------------------------
make_skill() {
  local dir="$WORK/plugins/stub-plugin/skills/$1"
  mkdir -p "$dir/evals"
  echo "# $1" >"$dir/SKILL.md"
  cat >"$dir/evals/evals.json" <<'JSON'
{"evals": [
  {"id": 1, "name": "first", "prompt": "do one", "assertions": ["does the thing"]},
  {"id": 2, "name": "second", "prompt": "do two", "assertions": ["does the thing"]}
]}
JSON
}
make_skill skill-a
make_skill skill-b

# A HOME with its own .claude, so the refusal check has something to compare
# against that the checkout is not under.
mkdir -p "$WORK/home/.claude"

# run_runner <modes> <args...>: sets OUT, RC; STUB_LOG is fresh per call.
run_runner() {
  local modes="$1"; shift
  export STUB_LOG="$WORK/stub.log"
  : >"$STUB_LOG"
  OUT=$(HOME="$WORK/home" PATH="$WORK/bin:$PATH" STUB_MODES="$modes" \
    RUN_EVALS_PLUGINS_DIR="$WORK/plugins" "$SCRIPT_DIR/run-evals.sh" "$@" 2>&1)
  RC=$?
}

expect_rc() { # name want
  if [ "$RC" -eq "$2" ]; then ok "$1 (exit $2)"; else not_ok "$1: want exit $2, got $RC" "$OUT"; fi
}
expect_out() { # name pattern
  if printf '%s\n' "$OUT" | grep -qE -- "$2"; then ok "$1"; else not_ok "$1: output lacks /$2/" "$OUT"; fi
}
expect_no_out() { # name pattern
  if printf '%s\n' "$OUT" | grep -qE -- "$2"; then not_ok "$1: output has /$2/" "$OUT"; else ok "$1"; fi
}

# --- one skill ----------------------------------------------------------------
run_runner "skill-a:pass" skill-a
expect_rc "graded run passes" 0
expect_out "graded run says so" "All assertions passed"

run_runner "skill-a:fail" skill-a
expect_rc "failing assertion fails" 1

run_runner "skill-a:none" skill-a
expect_rc "zero graded fails" 2
expect_out "zero graded is named" "NO EVALS GRADED"
expect_no_out "an executed session is not called not-executed" "DID NOT EXECUTE"

run_runner "skill-a:partial" skill-a
expect_rc "partly graded fails" 2
expect_out "partly graded is named" "only 1 of the 2 evals"

run_runner "skill-a:stray" skill-a
expect_rc "a stray graded directory does not stand in for an ungraded eval" 2
expect_out "the ungraded eval is named" "- second"

run_runner "skill-a:errored" skill-a
expect_rc "session that ran then errored fails as ungraded" 2
expect_out "the session's error is shown" "ended in an error"

run_runner "skill-a:empty" skill-a
expect_rc "grading with no expectations fails" 2

run_runner "skill-a:plan" skill-a
expect_rc "plan-mode session is not-executed" 4
expect_out "not-executed block is printed" "NESTED SESSION DID NOT EXECUTE"
expect_out "mode in effect is reported" "Permission mode in effect: plan"
expect_out "requested mode is reported" "Permission mode requested: acceptEdits"

run_runner "skill-a:denied" skill-a
expect_rc "all-denied session is not-executed" 4
expect_out "denials are counted" "Permission denials: 2"

run_runner "skill-a:silent" skill-a
expect_rc "session with no transcript fails as ungraded" 2
expect_out "missing transcript is named" "left no transcript"

# A suite with no evals must not compare zero graded to zero expected and pass.
make_skill skill-empty
echo '{"evals": []}' >"$WORK/plugins/stub-plugin/skills/skill-empty/evals/evals.json"
run_runner "" skill-empty
expect_rc "suite with no evals is refused" 3
if [ ! -s "$STUB_LOG" ]; then ok "suite with no evals starts no session"
else not_ok "suite with no evals starts no session"; fi
rm -rf "$WORK/plugins/stub-plugin/skills/skill-empty"

# --- how the session is started --------------------------------------------
run_runner "skill-a:pass" skill-a
LOG=$(head -n1 "$STUB_LOG")
# flag <name>: the value the runner passed after that flag, or empty.
flag() {
  python3 -c 'import json,sys
a = json.loads(sys.argv[1])["argv"]
print(a[a.index(sys.argv[2]) + 1] if sys.argv[2] in a else "")' "$LOG" "$1"
}
logged() { python3 -c 'import json,sys; print(json.loads(sys.argv[1])[sys.argv[2]])' "$LOG" "$1"; }
if [ "$(flag --permission-mode)" = acceptEdits ]; then ok "permission mode acceptEdits is passed"
else not_ok "permission mode acceptEdits is passed" "$LOG"; fi
if [ "$(flag --allowedTools)" = Bash ]; then ok "Bash is the one allowed tool"
else not_ok "Bash is the one allowed tool" "$LOG"; fi
if [ "$(flag --output-format)" = stream-json ]; then ok "transcript is requested as stream-json"
else not_ok "transcript is requested as stream-json" "$LOG"; fi
if [ -n "$(flag --add-dir)" ] && [ "$(flag --add-dir)" = "$(logged tmpdir)" ]; then
  ok "--add-dir is the session's TMPDIR"
else not_ok "--add-dir is the session's TMPDIR" "$LOG"; fi
if [ "$(logged tmpdir_exists)" = True ] && [ ! -e "$(logged tmpdir)" ]; then
  ok "scratch dir exists during the session and is removed after"
else not_ok "scratch dir exists during the session and is removed after" "$LOG"; fi
if [ "$(logged koto_home)" = "$(logged tmpdir)/koto-home" ] && [ "$(logged koto_home_exists)" = True ]; then
  ok "koto's root is in the scratch dir"
else not_ok "koto's root is in the scratch dir" "$LOG"; fi
if [ "$(logged cwd)" = "$(cd "$SCRIPT_DIR/.." && pwd -P)" ]; then
  ok "session runs from the repo root"
else not_ok "session runs from the repo root" "$LOG"; fi
if [ -s "$(find "$WORK/plugins/stub-plugin/skills/skill-a/evals/workspace" -name runner_session.jsonl | sort | tail -n1)" ]; then
  ok "transcript is kept in the iteration directory"
else not_ok "transcript is kept in the iteration directory"; fi

# The stub is the only thing started here, so no koto reads these values.
export KOTO_HOME="$WORK/callers-koto" KOTO_SESSIONS_BASE="$WORK/callers-sessions" KOTO_SESSION_TEST_MARKER=1
run_runner "skill-a:pass" skill-a
unset KOTO_HOME KOTO_SESSIONS_BASE KOTO_SESSION_TEST_MARKER
CALLERS=$(head -n1 "$STUB_LOG")
if python3 -c 'import json,sys
e = json.loads(sys.argv[1])
sys.exit(e["koto_home"] != e["tmpdir"] + "/koto-home"
         or e["koto_session_names"] != ["KOTO_SESSIONS_BASE", "KOTO_SESSION_BACKEND"])' "$CALLERS"; then
  ok "the caller's koto settings don't reach the session"
else not_ok "the caller's koto settings don't reach the session" "$CALLERS"; fi

# --- the model ----------------------------------------------------------------
# With no EVAL_MODEL the runner's named default reaches the nested session, so
# it never falls back to the host's settings default.
if [ "$(flag --model)" = sonnet ]; then ok "with no EVAL_MODEL, --model sonnet is passed"
else not_ok "with no EVAL_MODEL, --model sonnet is passed" "$LOG"; fi
expect_out "with no EVAL_MODEL, the run header names sonnet" "^  Model: sonnet$"

export EVAL_MODEL=claude-opus-4-5
run_runner "skill-a:pass" skill-a
unset EVAL_MODEL
LOG=$(head -n1 "$STUB_LOG")
expect_rc "a run with EVAL_MODEL set passes" 0
if [ "$(flag --model)" = claude-opus-4-5 ]; then ok "EVAL_MODEL reaches the session as --model"
else not_ok "EVAL_MODEL reaches the session as --model" "$LOG"; fi
expect_out "the run header names EVAL_MODEL" "^  Model: claude-opus-4-5$"

export EVAL_MODEL=claude-opus-4-5
run_runner "skill-a:pass,skill-b:pass" --all
unset EVAL_MODEL
if [ "$(wc -l <"$STUB_LOG" | tr -d ' ')" -ge 2 ] \
   && [ -z "$(python3 -c 'import json,sys
for line in open(sys.argv[1]):
    a = json.loads(line)["argv"]
    if "--model" not in a or a[a.index("--model") + 1] != "claude-opus-4-5":
        print("missing")' "$STUB_LOG")" ]; then
  ok "--all passes EVAL_MODEL to every skill's session"
else not_ok "--all passes EVAL_MODEL to every skill's session" "$(cat "$STUB_LOG")"; fi

export EVAL_MODEL="--dangerously-skip-permissions"
run_runner "skill-a:pass" skill-a
unset EVAL_MODEL
expect_rc "an EVAL_MODEL that is not a model name is a usage error" 1
expect_out "the bad EVAL_MODEL is explained" "EVAL_MODEL must be a model name"
if [ ! -s "$STUB_LOG" ]; then ok "a bad EVAL_MODEL starts no session"
else not_ok "a bad EVAL_MODEL starts no session" "$(cat "$STUB_LOG")"; fi

run_runner "" --help
expect_out "usage names EVAL_MODEL and its default" "EVAL_MODEL .*default: sonnet"

# --- --all ------------------------------------------------------------------
run_runner "skill-a:pass,skill-b:pass" --all
expect_rc "--all with every skill graded passes" 0
expect_out "--all says all passed" "All skills passed"

# The defect in issue 273: a skill that graded nothing was reported as passing.
run_runner "skill-a:pass,skill-b:none" --all
expect_rc "--all with a skill that graded nothing fails" 2
expect_out "--all names the ungraded skill" "Ungraded evals, missing outputs, or koto calls refused or missing: skill-b"
expect_no_out "--all does not claim success" "All skills passed"

run_runner "skill-a:fail,skill-b:pass" --all
expect_rc "--all with a failing assertion fails" 1
expect_out "--all names the failing skill" "Failed assertions: skill-a"

run_runner "skill-a:plan,skill-b:plan" --all
expect_rc "--all where no session executed" 4
expect_out "--all names skills whose session did not execute" "Nested session did not execute: skill-a skill-b"

run_runner "skill-a:fail,skill-b:none" --all
expect_rc "--all reports the more severe status" 2
expect_out "--all lists both causes (failed)" "Failed assertions: skill-a"
expect_out "--all lists both causes (ungraded)" "Ungraded evals, missing outputs, or koto calls refused or missing: skill-b"

# --- modes that start no session ------------------------------------------
run_runner "" --prep-only skill-a
if [ "$RC" -eq 0 ] && [ ! -s "$STUB_LOG" ]; then ok "--prep-only starts no session"
else not_ok "--prep-only starts no session" "$OUT"; fi
# --validate reads the latest iteration, which the --prep-only run just above
# created and left ungraded.
run_runner "" --validate skill-a
if [ ! -s "$STUB_LOG" ] && [ "$RC" -eq 2 ]; then ok "--validate starts no session and fails an ungraded iteration"
else not_ok "--validate starts no session and fails an ungraded iteration (exit $RC)" "$OUT"; fi

# --- choosing evals by name --------------------------------------------------
SKILL_A_WORK="$WORK/plugins/stub-plugin/skills/skill-a/evals/workspace"
# latest <workspace>: its newest iteration directory.
latest() {
  local n=1
  while [ -d "$1/iteration-$((n + 1))" ]; do n=$((n + 1)); done
  echo "$1/iteration-$n"
}
# evals_in <iteration>: the evals it has a directory for, on one line.
evals_in() { (cd "$1" && for d in */; do printf '%s ' "${d%/}"; done); }
# last_logged <key>: what the stub recorded under that key for the last session.
last_logged() { python3 -c 'import json,sys
print(json.loads(open(sys.argv[1]).readlines()[-1])[sys.argv[2]])' "$STUB_LOG" "$1"; }
# prompt: what the last session was asked.
prompt() { python3 -c 'import json,sys
a = json.loads(open(sys.argv[1]).readlines()[-1])["argv"]
print(a[a.index("-p") + 1])' "$STUB_LOG"; }
prompt_has() { grep -q -- "$1" <<<"$(prompt)"; } # pattern
no_session() { # name
  if [ ! -s "$STUB_LOG" ]; then ok "$1 starts no session"
  else not_ok "$1 starts no session"; fi
}

run_runner "skill-a:pass" skill-a second
expect_rc "a run with one chosen eval passes" 0
PREPARED=$(evals_in "$(latest "$SKILL_A_WORK")")
if [ "$PREPARED" = "second " ]; then ok "only the chosen eval is prepared"
else not_ok "the runner runs every eval of a skill or none: 'second' was chosen, prepared: $PREPARED"; fi
if prompt_has '^- second: TIER' && ! prompt_has '^- first: TIER'; then
  ok "the session is given the chosen eval alone"
else not_ok "the session is given the chosen eval alone"; fi
LISTED=$(python3 -c 'import json,sys; print(*[e["name"] for e in json.load(open(sys.argv[1]))["evals"]])' \
  "$(latest "$SKILL_A_WORK")/evals.json" 2>/dev/null)
if [ "$LISTED" = second ] && prompt_has "The evals to run are at: $(latest "$SKILL_A_WORK")/evals.json"; then
  ok "the list the session reads holds the chosen eval alone"
else not_ok "the list the session reads holds the chosen eval alone: '$LISTED'"; fi
expect_out "the chosen eval is all that was expected" "Evals expected: 1$"

run_runner "" --validate skill-a
expect_rc "--validate after a run with chosen evals passes" 0
expect_out "--validate expects the chosen evals" "Evals expected: 1$"

# An iteration from before the list was kept is checked against the suite.
rm -f "$(latest "$SKILL_A_WORK")/evals.json"
run_runner "" --validate skill-a
expect_rc "--validate of an iteration without a list wants the whole suite" 2
expect_out "the whole suite is expected there" "Evals expected: 2$"

run_runner "skill-a:partial" skill-a second first second
expect_rc "an ungraded chosen eval fails" 2
expect_out "a repeated name counts once" "Evals expected: 2$"
run_runner "" --validate skill-a
expect_rc "--validate fails an ungraded chosen eval" 2

BEFORE=$(latest "$SKILL_A_WORK")
run_runner "skill-a:pass" skill-a second nope
expect_rc "an unknown eval is refused" 1
expect_out "the unknown eval is named" "skill-a has no eval named 'nope'"
expect_out "the skill's evals are listed" "^  first$"
no_session "an unknown eval"
run_runner "" --prep-only skill-a nope
expect_rc "--prep-only refuses an unknown eval" 1
if [ "$(latest "$SKILL_A_WORK")" = "$BEFORE" ]; then ok "an unknown eval leaves no iteration behind"
else not_ok "an unknown eval leaves no iteration behind"; fi

run_runner "" --prep-only skill-a first
if [ "$RC" -eq 0 ] && [ "$(evals_in "$(latest "$SKILL_A_WORK")")" = "first " ]; then ok "--prep-only takes names"
else not_ok "--prep-only takes names (exit $RC)"; fi

run_runner "skill-a:pass,skill-b:pass" --all first
expect_rc "--all with an eval name is a usage error" 1
no_session "--all with an eval name"
run_runner "" --validate skill-a first
expect_rc "--validate with an eval name is a usage error" 1
expect_out "--validate says where its evals come from" "checks the evals its run chose"

# An eval with no name goes by eval-<id>, as its directory does.
make_skill skill-unnamed
echo '{"evals": [{"id": 7, "prompt": "do it"}, {"id": 8, "prompt": "do it"}]}' \
  >"$WORK/plugins/stub-plugin/skills/skill-unnamed/evals/evals.json"
run_runner "" skill-unnamed eval-8
expect_rc "an eval without a name is chosen as eval-<id>" 0
expect_out "only that one is expected" "Evals expected: 1$"
rm -rf "$WORK/plugins/stub-plugin/skills/skill-unnamed"

# bash 3.2, which macOS ships, looks for quotes in a heredoc inside $(...), so
# one apostrophe in the prompt's text would keep the script from parsing there.
APOSTROPHES=$(awk '/<<PROMPT$/{f=1} f && /\047/{print FNR": "$0} /^PROMPT$/{f=0; seen=1}
  END{if (!seen) print "no prompt found"}' "$SCRIPT_DIR/run-evals.sh")
if [ -z "$APOSTROPHES" ]; then ok "the prompt's text has no apostrophe"
else not_ok "the prompt's text has no apostrophe" "$APOSTROPHES"; fi

# --- missing outputs --------------------------------------------------------
# Every eval is graded and passes here, so only the missing output can fail it.
for side in without_skill with_skill; do
  for kind in NO EMPTY; do
    export "STUB_${kind}_OUTPUT=skill-a/second/$side"
    run_runner "skill-a:pass" skill-a
    unset "STUB_${kind}_OUTPUT"
    if [ "$kind" = NO ]; then what="missing $side output"; else what="$side output file of 0 bytes"; fi
    expect_rc "a $what fails the run" 2
    expect_out "a $what is named" "^    - second/$side$"
    expect_out "a $what is counted" "MISSING OUTPUTS: 1 of the 4 expected outputs"
    expect_no_out "a $what is no pass" "All assertions passed"
    run_runner "" --validate skill-a
    expect_rc "--validate fails a $what" 2
    expect_out "--validate names a $what" "^    - second/$side$"
  done
done

# A file in a subfolder is output too; the folder alone isn't.
run_runner "skill-a:pass" skill-a
OUTPUTS="$(latest "$WORK/plugins/stub-plugin/skills/skill-a/evals/workspace")/first/with_skill/outputs"
mkdir "$OUTPUTS/sub" && mv "$OUTPUTS/out.md" "$OUTPUTS/sub/"
run_runner "" --validate skill-a
expect_rc "an output in a subfolder counts" 0
rm "$OUTPUTS/sub/out.md"
run_runner "" --validate skill-a
expect_rc "an empty subfolder is no output" 2

export STUB_NO_OUTPUT=skill-a/second/without_skill
run_runner "skill-a:fail" skill-a
expect_rc "a failed assertion decides beside a missing output" 1
expect_out "the missing output beside it is still named" "^    - second/without_skill$"

run_runner "skill-a:pass,skill-b:pass" --all
expect_rc "--all with a missing output fails" 2
expect_out "--all names the skill with a missing output" "Ungraded evals, missing outputs, or koto calls refused or missing: skill-a$"
expect_no_out "--all does not claim success with a missing output" "All skills passed"
unset STUB_NO_OUTPUT

run_runner "skill-a:pass" skill-a
if prompt_has "Every agent, with or without the skill, must leave at least one file that is not empty"; then
  ok "the session is told that every agent leaves an output file"
else not_ok "the session is told that every agent leaves an output file"; fi
run_runner "" --help
expect_out "usage names the exit code of a missing output" "exits 2 .*no output"

# --- the limit on agents ------------------------------------------------------
run_runner "skill-a:pass" skill-a
if [ "$(last_logged max_agents)" = 4 ]; then ok "with no EVAL_MAX_AGENTS, the session's limit is 4"
else not_ok "with no EVAL_MAX_AGENTS, the session's limit is 4" "got $(last_logged max_agents)"; fi
if prompt_has "at most 4 agents at once"; then ok "the session is told the default limit"
else not_ok "the session is told the default limit"; fi
expect_out "the header names the default limit" "^  Agents at once: 4$"

export EVAL_MAX_AGENTS=2
run_runner "skill-a:pass" skill-a
if [ "$RC" -eq 0 ] && [ "$(last_logged max_agents)" = 2 ]; then ok "EVAL_MAX_AGENTS reaches the session"
else not_ok "EVAL_MAX_AGENTS reaches the session (exit $RC)" "got $(last_logged max_agents)"; fi
if prompt_has "at most 2 agents at once"; then ok "the session is told the given limit"
else not_ok "the session is told the given limit"; fi
expect_out "the header names the given limit" "^  Agents at once: 2$"

for bad in 0 -1 two 2.5 "4 x" 007; do
  export EVAL_MAX_AGENTS="$bad"
  run_runner "skill-a:pass" skill-a
  expect_rc "EVAL_MAX_AGENTS='$bad' is refused" 1
  expect_out "EVAL_MAX_AGENTS='$bad' is explained" "EVAL_MAX_AGENTS must be a whole number"
  no_session "EVAL_MAX_AGENTS='$bad'"
done
# In a locale like this one, a range such as 0-9 also covers a fullwidth 4.
# Without the locale bash falls back to C, and the check holds there anyway.
if ! grep -qiE '^en_US\.utf-?8$' <<<"$(locale -a 2>/dev/null)"; then
  echo "note the locale en_US.UTF-8 is missing here, so the next check runs in C and can't show the difference"
fi
export EVAL_MAX_AGENTS="４"
OUT=$(export LC_ALL=en_US.UTF-8; run_runner "skill-a:pass" skill-a; printf '%s\n' "$OUT" "exit $RC") 2>/dev/null
expect_out "a digit that isn't ASCII is refused" "^exit 1$"
expect_out "the refusal asks for plain digits" "EVAL_MAX_AGENTS must be a whole number in plain digits 0-9"
no_session "EVAL_MAX_AGENTS with a digit that isn't ASCII"
export EVAL_MAX_AGENTS=007
run_runner "skill-a:pass" --all
expect_rc "--all refuses a bad EVAL_MAX_AGENTS" 1
no_session "--all with a bad EVAL_MAX_AGENTS"
unset EVAL_MAX_AGENTS

# --- extra instructions for the agents ----------------------------------------
EXTRA="$WORK/extra.txt"
# Characters a shell or a heredoc would change, to show the text goes unchanged.
printf '%s\n' 'Stay in $HOME/`pwd`, "always".' '' '  - Use a \n as typed.' >"$EXTRA"

run_runner "skill-a:pass" skill-a
expect_out "the header says when there are no extra instructions" "^  Extra instructions: none$"
if ! prompt_has "EXTRA INSTRUCTIONS"; then ok "a run without them doesn't mention them to the session"
else not_ok "a run without them doesn't mention them to the session"; fi

export EVAL_EXTRA_INSTRUCTIONS="$EXTRA"
run_runner "skill-a:pass" skill-a
expect_rc "a run with extra instructions passes" 0
if python3 -c 'import sys
sys.exit(open(sys.argv[2]).read() not in sys.argv[1])' "$(prompt)" "$EXTRA"; then
  ok "the text reaches the session word for word"
else not_ok "the text reaches the session word for word"; fi
if prompt_has "Put that text, word for word, at the top of the prompt of every agent"; then
  ok "the session is told to pass it to every agent"
else not_ok "the session is told to pass it to every agent"; fi
expect_out "the header names the file" "^  Extra instructions: $EXTRA"
expect_out "the header says they aren't enforced" "^  Extra instructions: .*asked to pass them on.*not enforced"

run_runner "skill-a:pass,skill-b:pass" --all
if [ "$(grep -c 'Put that text, word for word' "$STUB_LOG")" -eq 2 ]; then
  ok "--all gives them to every skill's session"
else not_ok "--all gives them to every skill's session"; fi

# A file named relative to the caller's folder is found, though the session
# itself starts in the repo root.
OUT=$(cd "$WORK" && export STUB_LOG && : >"$STUB_LOG" && EVAL_EXTRA_INSTRUCTIONS=extra.txt HOME="$WORK/home" \
  PATH="$WORK/bin:$PATH" RUN_EVALS_PLUGINS_DIR="$WORK/plugins" "$SCRIPT_DIR/run-evals.sh" skill-a 2>&1)
if prompt_has "Use a .n as typed"; then ok "a relative path is taken from the caller's folder"
else not_ok "a relative path is taken from the caller's folder" "$OUT"; fi

refused_extra() { # name file reason
  local before
  before=$(latest "$SKILL_A_WORK")
  for target in skill-a --all; do
    export EVAL_EXTRA_INSTRUCTIONS="$2"
    run_runner "skill-a:pass" "$target"
    expect_rc "$1 is refused ($target)" 1
    expect_out "$1 is explained ($target)" "EVAL_EXTRA_INSTRUCTIONS.*$3"
    no_session "$1 ($target)"
  done
  if [ "$(latest "$SKILL_A_WORK")" = "$before" ]; then ok "$1 leaves no iteration behind"
  else not_ok "$1 leaves no iteration behind"; fi
}
: >"$WORK/empty.txt"
printf ' \n\t\n' >"$WORK/blank.txt"
printf 'not for you\n' >"$WORK/unreadable.txt"
chmod 000 "$WORK/unreadable.txt"
refused_extra "a missing file" "$WORK/no-such.txt" "no such file"
refused_extra "a folder" "$WORK/home" "no such file"
refused_extra "an empty file" "$WORK/empty.txt" "is empty"
refused_extra "a blank file" "$WORK/blank.txt" "is empty"
# A variable meant to name a file, but set to nothing, must not run without it.
refused_extra "an empty EVAL_EXTRA_INSTRUCTIONS" "" "names no file"
if [ -r "$WORK/unreadable.txt" ]; then echo "skip an unreadable file: this user can read any file"
else refused_extra "an unreadable file" "$WORK/unreadable.txt" "can't be read"; fi
unset EVAL_EXTRA_INSTRUCTIONS

run_runner "" --help
expect_out "usage names EVAL_EXTRA_INSTRUCTIONS" "^  EVAL_EXTRA_INSTRUCTIONS"
expect_out "usage says they aren't enforced" "nothing enforces"

# --- the run header -----------------------------------------------------------
# A repository of the test's own, so the test can change a tracked file.
REPO="$WORK/repo"
mkdir -p "$REPO/scripts" "$REPO/plugins"
REPO=$(cd "$REPO" && pwd)
cp "$SCRIPT_DIR/run-evals.sh" "$SCRIPT_DIR/classify-eval-session.py" "$SCRIPT_DIR/without-session-env.sh" "$REPO/scripts/"
cp -R "$WORK/plugins/stub-plugin" "$REPO/plugins/"
rm -rf "$REPO"/plugins/stub-plugin/skills/*/evals/workspace
echo 'workspace/' >"$REPO/.gitignore"
repo_git() {
  HOME="$WORK/home" GIT_CONFIG_NOSYSTEM=1 git -C "$REPO" -c user.name=t -c user.email=t@example.invalid "$@"
}
repo_git init -q
repo_git add -A
repo_git commit -q -m suite
REPO_HEAD=$(repo_git rev-parse HEAD)
run_in_repo() { # args...: like run_runner, with the runner and suite in $REPO
  export STUB_LOG="$WORK/stub.log"
  : >"$STUB_LOG"
  OUT=$(HOME="$WORK/home" GIT_CONFIG_NOSYSTEM=1 PATH="$WORK/bin:$PATH" "$REPO/scripts/run-evals.sh" "$@" 2>&1)
  RC=$?
}

run_in_repo skill-a second
expect_out "the header names the commit" "^  Commit: $REPO_HEAD$"
expect_out "the header names the folder" "^  Folder: $REPO$"
expect_out "a clean checkout is called clean" "^  Uncommitted changes: none in tracked files$"
expect_out "the header names the chosen evals" "^  Evals: 1 of 2 \(second\)$"

echo "changed" >>"$REPO/plugins/stub-plugin/skills/skill-a/SKILL.md"
run_in_repo skill-a
expect_out "uncommitted changes are reported" "^  Uncommitted changes: yes, in 1 tracked file"
expect_out "a run of every eval says so" "^  Evals: all 2$"
HEADER_AT=$(printf '%s\n' "$OUT" | grep -n '^  Commit: ' | head -n1 | cut -d: -f1)
SESSION_AT=$(printf '%s\n' "$OUT" | grep -n 'stub session for' | head -n1 | cut -d: -f1)
if [ -n "$HEADER_AT" ] && [ -n "$SESSION_AT" ] && [ "$HEADER_AT" -lt "$SESSION_AT" ]; then
  ok "the header comes before the session"
else not_ok "the header comes before the session"; fi

# A result is kept, so what it measured is kept with it.
run_in_repo --validate skill-a
expect_out "--validate names the commit the run measured" "^  Commit: $REPO_HEAD$"
expect_out "--validate says the checkout was changed" "^  Uncommitted changes: yes"

mv "$REPO/.git" "$REPO/not-git"
run_in_repo skill-a
expect_out "a commit that can't be read is called unknown" "^  Commit: unknown"
expect_out "changes that can't be read are not called clean" "^  Uncommitted changes: unknown"
mv "$REPO/not-git" "$REPO/.git"

run_runner "" --help
expect_out "usage names the evals" "<skill-name> \[<eval>\.\.\.\]"
expect_out "usage names EVAL_MAX_AGENTS and its default" "EVAL_MAX_AGENTS .*default: 4"

# --- the koto an eval runs -----------------------------------------------------
# The caller's names, where every one of them would do harm.
CALLERS_NAMES="KOTO_HOME KOTO_SESSIONS_BASE KOTO_SESSION_BACKEND KOTO_SESSION_CLOUD_ENDPOINT
  KOTO_SESSION_CLOUD_BUCKET KOTO_SESSION_CLOUD_REGION KOTO_SESSION_CLOUD_PATH_STYLE
  KOTO_SESSION_CLOUD_ACCESS_KEY KOTO_SESSION_CLOUD_SECRET_KEY KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS
  KOTO_SESSION_CLOUD_FLOOR_WINDOW_SECS KOTO_DECIDER KOTO_DECIDER_API_KEY KOTO_DECIDER_ENDPOINT
  KOTO_ANCHOR KOTO_DISPATCHER_ANCHOR KOTO_DISPATCHER_PREFIX KOTO_AUTHORITY"
# What a session's command sees of the names the tests read is written to $SEEN,
# one NAME=value per entry. The rest of the environment isn't written anywhere.
SEEN="$WORK/seen.env"
cat >"$WORK/look.sh" <<LOOK
: >"$SEEN"
for name in $(echo $CALLERS_NAMES) KOTO_WORKFLOWS_DIR PATH BASH_ENV FLEET_EVENT_SINK CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS; do
  if [ -n "\${!name+set}" ]; then printf '%s=%s\0' "\$name" "\${!name}" >>"$SEEN"; fi
done
koto probe </dev/null
LOOK
# seen <name>: its value in the session's command, or "not seen" when it isn't
# set there, isn't one of the names above, or nothing was written. That differs
# from an empty value, so a check for one can't pass on a name nobody looked at.
seen() { python3 -c 'import sys
env = dict(e.split("=", 1) for e in open(sys.argv[1]).read().split("\0") if "=" in e)
print(env.get(sys.argv[2], "not seen"))' "$SEEN" "$1" 2>/dev/null || echo "not seen"; }
calls() { cat "$(latest "$1")/koto_calls.log" 2>/dev/null; } # workspace
REPO_WORK="$REPO/plugins/stub-plugin/skills/skill-a/evals/workspace"

is() { # name got want
  if [ "$2" = "$3" ]; then ok "$1"; else not_ok "$1" "want: $3
got:  $2"; fi
}

echo 'export KOTO_DECIDER=callers-value-again' >"$WORK/callers-value.sh"
export STUB_RUN="$WORK/look.sh"
(
  for name in $CALLERS_NAMES; do export "$name=callers-value"; done
  export BASH_ENV="$WORK/callers-value.sh" CLAUDE_ENV_FILE="$WORK/callers-value.sh"
  run_in_repo skill-a
  printf '%s\n' "$OUT" "exit $RC" >"$WORK/callers.out"
)
OUT=$(cat "$WORK/callers.out")
expect_out "a run started with the caller's koto settings passes" "^exit 0$"
is "none of the caller's koto values reach the session" "$(last_logged callers_names)" "[]"
is "its koto call has the run's settings" "$(calls "$REPO_WORK")" "right"
is "HOME stays the caller's" "$(last_logged home)" "$WORK/home"

# A settings file in the checkout, made here and never committed.
mkdir -p "$REPO/.claude"
# write_settings <NAME=value>...: a settings file with that env block.
write_settings() {
  python3 -c 'import json, sys
json.dump({"env": dict(p.split("=", 1) for p in sys.argv[2:])}, open(sys.argv[1], "w"))' \
    "$REPO/.claude/settings.json" "$@"
}
SETTINGS=("PATH=$WORK/bin:$PATH" BASH_ENV="$WORK/callers-value.sh" CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS=99 FLEET_EVENT_SINK=on
  KOTO_WORKFLOWS_DIR=settings-value)
for name in $CALLERS_NAMES; do SETTINGS+=("$name=settings-value"); done
write_settings "${SETTINGS[@]}"
export STUB_SETTINGS=1
run_in_repo skill-a
expect_rc "a run in a checkout with koto settings passes" 0
SCRATCH=$(last_logged tmpdir)
is "KOTO_HOME wins over the settings file" "$(seen KOTO_HOME)" "$SCRATCH/koto-home"
is "KOTO_SESSIONS_BASE wins over the settings file" "$(seen KOTO_SESSIONS_BASE)" "$SCRATCH/koto-home/sessions"
is "KOTO_SESSION_BACKEND wins over the settings file" "$(seen KOTO_SESSION_BACKEND)" "local"
is "the agent limit wins over the settings file" "$(seen CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS)" "4"
is "the event sink stays off" "$(seen FLEET_EVENT_SINK)" "off"
is "PATH wins over the settings file" "$(seen PATH | cut -d: -f1)" "$SCRATCH/bin"
is "BASH_ENV of the settings file is emptied" "$(seen BASH_ENV)" ""
is "KOTO_WORKFLOWS_DIR of the settings file is emptied" "$(seen KOTO_WORKFLOWS_DIR)" ""
for name in $CALLERS_NAMES; do
  case "$name" in KOTO_HOME | KOTO_SESSIONS_BASE | KOTO_SESSION_BACKEND) continue ;; esac
  is "$name of the settings file is emptied" "$(seen "$name")" ""
done
is "a koto call there has the run's settings" "$(calls "$REPO_WORK")" "right"

# A name the script doesn't know can't be emptied, so the guard refuses.
write_settings KOTO_SESSION_FUTURE=settings-value
rm -f "$REC".*
run_in_repo skill-a
expect_rc "a refused koto call fails a run whose assertions all passed" 2
expect_out "the refused calls are counted" "KOTO CALLS REFUSED: 1 koto calls"
expect_no_out "a refused call is no pass" "All assertions passed"
is "the unknown name is logged" "$(calls "$REPO_WORK")" "wrong: KOTO_SESSION_FUTURE"
if [ ! -e "$REC.starts" ]; then ok "the refused call starts no koto"; else not_ok "the refused call starts no koto"; fi
expect_no_out "its value isn't printed" "settings-value"
run_in_repo --validate skill-a
expect_rc "--validate fails a run with a refused call" 2
export STUB_MODES="skill-a:fail"
run_in_repo skill-a
expect_rc "a failed assertion decides beside a refused call" 1
expect_out "the refused call beside it is counted" "0 right, 1 wrong and refused"
unset STUB_MODES STUB_SETTINGS
rm "$REPO/.claude/settings.json"

# Whether a call is expected comes from the eval. "first" needs koto here.
cat >"$REPO/plugins/stub-plugin/skills/skill-a/evals/evals.json" <<'JSON'
{"evals": [
  {"id": 1, "name": "first", "calls_koto": true, "prompt": "do one", "assertions": ["does the thing"]},
  {"id": 2, "name": "second", "prompt": "do two", "assertions": ["does the thing"]}
]}
JSON
run_in_repo skill-a first
expect_rc "an expected koto call that came passes" 0
expect_out "the right calls are counted" "1 right, 0 wrong and refused"

# The plugin's hooks call koto whether or not an agent does.
cat >"$WORK/hooks.sh" <<'HOOKS'
koto session anchor open --harness-session=a-session </dev/null
koto wait touch --harness-session a-session </dev/null
HOOKS
cp "$WORK/hooks.sh" "$WORK/hooks-and-agent.sh"
echo 'koto probe </dev/null' >>"$WORK/hooks-and-agent.sh"
export STUB_RUN="$WORK/hooks.sh"
run_in_repo skill-a first
expect_rc "the hooks' calls alone aren't the expected call" 2
expect_out "the hooks' calls are counted apart" "0 right, 0 wrong and refused, 2 like the plugin's hooks make"
is "the hooks' calls have a word of their own" "$(calls "$REPO_WORK")" "hook
hook"
export STUB_RUN="$WORK/hooks-and-agent.sh"
run_in_repo skill-a first
expect_rc "a call beside the hooks' is the expected call" 0
expect_out "it is counted apart from the hooks'" "1 right, 0 wrong and refused, 2 like the plugin's hooks make"
unset STUB_RUN
run_in_repo skill-a first
expect_rc "an expected koto call that is missing fails the run" 2
expect_out "the missing call is explained" "no koto call was logged although one was expected"
run_in_repo --validate skill-a
expect_rc "--validate fails a run whose expected call is missing" 2
export STUB_MODES="skill-a:fail"
run_in_repo skill-a first
expect_rc "a failed assertion decides beside a missing call" 1
unset STUB_MODES
# A session that deletes its log doesn't get out of the check.
cat >"$WORK/delete-log.sh" <<DELETE
koto probe </dev/null
rm "$REPO_WORK"/iteration-*/koto_calls.log
DELETE
export STUB_RUN="$WORK/delete-log.sh"
run_in_repo skill-a first
unset STUB_RUN
expect_rc "a deleted log counts as no koto call" 2
expect_out "the call missing from a deleted log is explained" "no koto call was logged although one was expected"
run_in_repo skill-a second
expect_rc "no call passes where none is expected" 0
expect_out "the run still says that none was logged" "no koto call was logged$"
rm -f "$(latest "$REPO_WORK")/koto_calls.log"
run_in_repo --validate skill-a
expect_out "--validate says that an iteration has no log" "not logged in this iteration$"
run_in_repo skill-a first
rm -f "$(latest "$REPO_WORK")/koto_calls.log"
run_in_repo --validate skill-a
expect_rc "--validate passes an iteration from before the log was kept" 0
expect_out "and says that an expected call wasn't checked" "not logged in this iteration, so nobody checked whether koto was called"
run_in_repo --prep-only skill-a first
expect_out "--prep-only says which store its evals use" "uses your own store"

# The names of sessions and anchors, and the temporary folder.
cat >"$WORK/leave.sh" <<'LEAVE'
mkdir -p "$KOTO_SESSIONS_BASE/my-session" "$KOTO_SESSIONS_BASE/anchor-mine"
echo "a line in a session" >"$KOTO_SESSIONS_BASE/my-session/state"
LEAVE
export STUB_RUN="$WORK/leave.sh"
for mode in pass silent; do
  run_runner "skill-a:$mode" skill-a
  expect_out "the session is named ($mode)" "^  my-session$"
  expect_out "the anchor is named ($mode)" "^  anchor-mine$"
  expect_no_out "nothing of a session but its name is printed ($mode)" "a line in a session"
  if [ -n "$(last_logged tmpdir)" ] && [ ! -e "$(last_logged tmpdir)" ]; then ok "the temporary folder is removed ($mode)"
  else not_ok "the temporary folder is removed ($mode)"; fi
  export EVAL_KEEP_SCRATCH=1
  run_runner "skill-a:$mode" skill-a
  unset EVAL_KEEP_SCRATCH
  KEPT=$(last_logged tmpdir)
  expect_out "EVAL_KEEP_SCRATCH=1 prints the folder ($mode)" "^Kept the temporary folder: $KEPT$"
  if [ -d "$KEPT/koto-home/sessions/my-session" ]; then ok "EVAL_KEEP_SCRATCH=1 keeps the folder ($mode)"
  else not_ok "EVAL_KEEP_SCRATCH=1 keeps the folder ($mode)"; fi
  rm -rf "$KEPT"
done
export EVAL_KEEP_SCRATCH=0
run_runner "skill-a:pass" skill-a
unset EVAL_KEEP_SCRATCH
if [ -n "$(last_logged tmpdir)" ] && [ ! -e "$(last_logged tmpdir)" ]; then ok "any other EVAL_KEEP_SCRATCH removes the folder"
else not_ok "any other EVAL_KEEP_SCRATCH removes the folder"; fi

# A relative TMPDIR, and one with characters a shell reads.
export STUB_RUN="$WORK/look.sh"
mkdir "$WORK/relative" "$WORK/it's a \$folder"
for tmp in relative "$WORK/it's a \$folder"; do
  OLD_TMPDIR=${TMPDIR-}
  export TMPDIR="$tmp"
  cd "$WORK" || exit 1
  run_in_repo skill-a
  cd - >/dev/null || exit 1
  if [ -n "$OLD_TMPDIR" ]; then TMPDIR="$OLD_TMPDIR"; else unset TMPDIR; fi
  case "$(last_logged koto_home)" in
    /*) ok "koto's home is an absolute path with TMPDIR=$(basename "$tmp")" ;;
    *) not_ok "koto's home is an absolute path with TMPDIR=$(basename "$tmp")" "$(last_logged koto_home)" ;;
  esac
  is "a koto call is right with TMPDIR=$(basename "$tmp")" "$(calls "$REPO_WORK")" "right"
done

# A colon in the folder's real path would split the session's PATH. It can come
# from TMPDIR itself, from the folder a relative one is in, or through a link.
mkdir -p "$WORK/with:colon/below"
ln -s "$WORK/with:colon" "$WORK/link-colon"
BEFORE=$(latest "$REPO_WORK")
for tmp in "$WORK/with:colon" below "$WORK/link-colon"; do
  OLD_TMPDIR=$TMPDIR
  export TMPDIR="$tmp"
  cd "$WORK/with:colon" || exit 1
  run_in_repo skill-a
  cd - >/dev/null || exit 1
  TMPDIR="$OLD_TMPDIR"
  what="a colon in the real path with TMPDIR=$(basename "$tmp")"
  expect_rc "$what is refused" 3
  expect_out "$what is explained" "the temporary folder's real path has a colon"
  no_session "$what"
done
is "a refused folder leaves no iteration behind" "$(latest "$REPO_WORK")" "$BEFORE"

# A koto that the caller's PATH names by a relative folder. The session starts
# in another folder, where that name leads nowhere.
mkdir "$WORK/near"
printf '#!/bin/sh\necho started >>"%s"\n' "$WORK/near.starts" >"$WORK/near/koto"
chmod +x "$WORK/near/koto"
cd "$WORK" || exit 1
: >"$STUB_LOG"
HOME="$WORK/home" PATH="near:$WORK/bin:$PATH" "$REPO/scripts/run-evals.sh" skill-a >/dev/null 2>&1
cd - >/dev/null || exit 1
is "a koto found through a relative PATH entry is started" "$(cat "$WORK/near.starts" 2>/dev/null)" started

# --- the guard -----------------------------------------------------------------
# One run leaves its folder, and plain koto is then called on that session's
# PATH, in an environment built from nothing.
export EVAL_KEEP_SCRATCH=1
run_in_repo skill-a
unset EVAL_KEEP_SCRATCH STUB_RUN
LOG=$(head -n1 "$STUB_LOG")
SCRATCH=$(logged tmpdir)
SESSION_ID=$(flag --session-id)
SESSION_PATH=$(seen PATH)
CALLS="$(latest "$REPO_WORK")/koto_calls.log"
KHOME="$SCRATCH/koto-home"
mkdir -p "$SCRATCH"
if grep -qF "finds the one in $SCRATCH/bin" <<<"$(prompt)"; then ok "the session is told which folder's koto to run"
else not_ok "the session is told which folder's koto to run"; fi
if prompt_has "Every agent must run koto as plain koto"; then ok "the session is told to use plain koto"
else not_ok "the session is told to use plain koto"; fi
if grep -qE '^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$' <<<"$SESSION_ID"; then ok "the session gets an id"
else not_ok "the session gets an id" "$SESSION_ID"; fi
run_in_repo skill-a
NEXT_ID=$(LOG=$(head -n1 "$STUB_LOG"); flag --session-id)
if [ -n "$NEXT_ID" ] && [ "$NEXT_ID" != "$SESSION_ID" ]; then ok "every session gets its own id"
else not_ok "every session gets its own id"; fi

# koto_with <env argument>...: call koto with the right values, changed by those
# arguments to env (-u NAME or NAME=value). Sets GOT and GOT_RC.
koto_with() {
  : >"$CALLS"
  rm -f "$REC".*
  GOT=$(env -i HOME="$WORK/home" PATH="$SESSION_PATH" TMPDIR="$SCRATCH" KOTO_HOME="$KHOME" \
    KOTO_SESSIONS_BASE="$KHOME/sessions" KOTO_SESSION_BACKEND=local env "$@" koto probe 2>&1 </dev/null)
  GOT_RC=$?
}
judge_refused() { # name names value
  local problem=""
  [ "$GOT_RC" -eq 126 ] || problem="exit $GOT_RC"
  [ ! -e "$REC.starts" ] || problem="$problem; koto was started"
  [ "$(cat "$CALLS")" = "wrong: $2" ] || problem="$problem; log: $(cat "$CALLS")"
  case "$GOT" in *"values: $2") ;; *) problem="$problem; printed: $GOT" ;; esac
  if [ -n "$3" ]; then
    case "$GOT$(cat "$CALLS")" in *"$3"*) problem="$problem; the value is shown" ;; esac
  fi
  if [ -z "$problem" ]; then ok "refused: $1"; else not_ok "refused: $1" "$problem"; fi
}
refused() { # name names value env-argument...
  local name="$1" names="$2" value="$3"
  shift 3
  koto_with "$@"
  judge_refused "$name" "$names" "$value"
}
right() { # name env-argument...
  local name="$1" problem=""
  shift
  koto_with "$@"
  [ "$GOT_RC" -eq 7 ] || problem="exit $GOT_RC"
  [ -e "$REC.starts" ] || problem="$problem; koto wasn't started"
  [ "$(cat "$CALLS")" = right ] || problem="$problem; log: $(cat "$CALLS")"
  if [ -z "$problem" ]; then ok "let through: $name"; else not_ok "let through: $name" "$problem $GOT"; fi
}

AWAY="$WORK/elsewhere"
mkdir -p "$AWAY/deep" "$AWAY/koto-home" "$AWAY/sessions" "${KHOME}2/sessions" "$KHOME/sessions2" "$SCRATCH/other"
ln -s "$AWAY" "$WORK/link-away"
ln -s "$AWAY/deep" "$SCRATCH/link"
ln -s "$KHOME" "$WORK/link-home"

refused "home unset" KOTO_HOME "" -u KOTO_HOME
refused "home empty" KOTO_HOME "" KOTO_HOME=
refused "home elsewhere" KOTO_HOME "$AWAY" KOTO_HOME="$AWAY"
refused "home is a neighbour with a longer name" KOTO_HOME "${KHOME}2" KOTO_HOME="${KHOME}2"
refused "home leaves the right one through .." KOTO_HOME "$SCRATCH" KOTO_HOME="$KHOME/../other"
refused "home reads right but passes a link and .." KOTO_HOME "$SCRATCH" KOTO_HOME="$SCRATCH/link/../koto-home"
refused "home is a link elsewhere" KOTO_HOME "$WORK/link-away" KOTO_HOME="$WORK/link-away"
refused "home doesn't exist" KOTO_HOME "$WORK/none" KOTO_HOME="$WORK/none"
cd "$SCRATCH" || exit 1
refused "home relative" KOTO_HOME "koto-home" KOTO_HOME=koto-home
cd - >/dev/null || exit 1
mv "$KHOME" "$KHOME.aside" 2>/dev/null
ln -s "$AWAY" "$KHOME"
refused "home replaced by a link" "KOTO_HOME, KOTO_SESSIONS_BASE" "$AWAY"
rm "$KHOME"
mv "$KHOME.aside" "$KHOME" 2>/dev/null

refused "sessions folder unset" KOTO_SESSIONS_BASE "" -u KOTO_SESSIONS_BASE
refused "sessions folder empty" KOTO_SESSIONS_BASE "" KOTO_SESSIONS_BASE=
refused "sessions folder elsewhere" KOTO_SESSIONS_BASE "$AWAY" KOTO_SESSIONS_BASE="$AWAY/sessions"
refused "sessions folder is a neighbour" KOTO_SESSIONS_BASE "$KHOME" KOTO_SESSIONS_BASE="$KHOME/sessions2"
refused "sessions folder is a link elsewhere" KOTO_SESSIONS_BASE "link-away" KOTO_SESSIONS_BASE="$WORK/link-away"

refused "backend unset" KOTO_SESSION_BACKEND "" -u KOTO_SESSION_BACKEND
refused "backend empty" KOTO_SESSION_BACKEND "" KOTO_SESSION_BACKEND=
refused "backend cloud" KOTO_SESSION_BACKEND cloud KOTO_SESSION_BACKEND=cloud

for name in $CALLERS_NAMES KOTO_SESSION_FUTURE; do
  case "$name" in KOTO_HOME | KOTO_SESSIONS_BASE | KOTO_SESSION_BACKEND) continue ;; esac
  refused "$name set" "$name" callers-value "$name=callers-value"
done
refused "anchor with a letter added" KOTO_ANCHOR "$SESSION_ID" KOTO_ANCHOR="anchor-${SESSION_ID}x"
refused "dispatcher with a letter added" KOTO_DISPATCHER_ANCHOR "$SESSION_ID" KOTO_DISPATCHER_ANCHOR="anchor-${SESSION_ID}x"
refused "two wrong at once" "KOTO_HOME, KOTO_DECIDER" callers-value KOTO_HOME="$AWAY" KOTO_DECIDER=callers-value
refused "a name with other characters isn't repeated" "odd name" KOTO_SESSION_lower KOTO_SESSION_lower=1

rm -f "$CALLS.aside"
mv "$CALLS" "$CALLS.aside" 2>/dev/null
mkdir "$CALLS"
rm -f "$REC".*
GOT=$(env -i PATH="$SESSION_PATH" KOTO_HOME="$KHOME" KOTO_SESSIONS_BASE="$KHOME/sessions" \
  KOTO_SESSION_BACKEND=local koto probe 2>&1 </dev/null)
GOT_RC=$?
if [ "$GOT_RC" -eq 126 ] && [ ! -e "$REC.starts" ] && grep -q "can't be logged" <<<"$GOT"; then
  ok "refused: a call that can't be logged"
else not_ok "refused: a call that can't be logged" "exit $GOT_RC $GOT"; fi
rmdir "$CALLS"
mv "$CALLS.aside" "$CALLS" 2>/dev/null

right "the run's own values" HOME="$WORK/home"
is "the event sink is off for a session's koto" "$(cat "$REC.sink" 2>/dev/null)" off
right "the session's own anchor" KOTO_ANCHOR="anchor-$SESSION_ID" KOTO_DISPATCHER_ANCHOR="anchor-$SESSION_ID"
EMPTIED=()
for name in $CALLERS_NAMES; do
  case "$name" in KOTO_HOME | KOTO_SESSIONS_BASE | KOTO_SESSION_BACKEND) continue ;; esac
  EMPTIED+=("$name=")
done
right "the other names set to empty" "${EMPTIED[@]}"
right "the right home through a link" KOTO_HOME="$WORK/link-home"
# koto passes a gate's command and a background action these names and no event
# sink setting.
right "a gate's command" KOTO_TICK_SESSION=a-session
is "the event sink is off for a gate's koto" "$(cat "$REC.sink" 2>/dev/null)" off
right "a background action" KOTO_BACKGROUND_OF=a-session
is "the event sink is off for a background action's koto" "$(cat "$REC.sink" 2>/dev/null)" off

# RIGHT is the environment a call needs, for the calls koto_with can't make.
RIGHT=(PATH="$SESSION_PATH" KOTO_HOME="$KHOME" KOTO_SESSIONS_BASE="$KHOME/sessions" KOTO_SESSION_BACKEND=local)
: >"$CALLS"
rm -f "$REC".*
NEWLINE=$'new\nline'
printf 'typed in\nand more' | env -i "${RIGHT[@]}" koto next 'a b' "it's" '"q" $x' "$NEWLINE" '' >/dev/null 2>&1
is "koto's exit code comes back" "$?" 7
is "koto gets its arguments unchanged" "$(cat "$REC.args" 2>/dev/null)" "[next][a b][it's][\"q\" \$x][$NEWLINE][]"
is "koto gets its input unchanged" "$(cat "$REC.stdin" 2>/dev/null)" "typed in
and more"
is "the call is logged without its arguments" "$(cat "$CALLS")" right

# logged_as <name> <line> <koto argument>...: a call that must start koto with
# those arguments and be logged as that line.
logged_as() {
  local name="$1" line="$2" args
  shift 2
  : >"$CALLS"
  rm -f "$REC".*
  env -i "${RIGHT[@]}" koto "$@" >/dev/null 2>&1 </dev/null
  args=$(printf '[%s]' "$@")
  is "$name" "$(cat "$CALLS") $(cat "$REC.args" 2>/dev/null)" "$line $args"
}
logged_as "the start hook's call gets its own word" hook session anchor open --harness-session=a
logged_as "the wait hook's call gets its own word" hook wait touch --harness-session a
logged_as "another session command is no hook's" right session list
logged_as "another wait command is no hook's" right wait set
logged_as "session alone is no hook's" right session
logged_as "a longer word is no hook's" right session anchors
logged_as "the two words as one argument are no hook's" right 'session anchor'
logged_as "the two words later on are no hook's" right next session anchor
: >"$CALLS"
rm -f "$REC".*
env -i "${RIGHT[@]}" KOTO_DECIDER=callers-value koto session anchor open >/dev/null 2>&1 </dev/null
is "a hook's call with a wrong value is refused" "$? $(cat "$CALLS")" "126 wrong: KOTO_DECIDER"

: >"$CALLS"
for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33 34 35 36 37 38 39 40; do
  env -i "${RIGHT[@]}" koto probe >/dev/null 2>&1 </dev/null &
done
wait
is "40 calls at once leave 40 whole lines" "$(sort "$CALLS" | uniq -c | tr -s ' ' | sed 's/^ //')" "40 right"
rm -rf "$SCRATCH"

# Without a koto on the caller's PATH the session has none either. The folder has
# every system command except a koto that may be among them.
mkdir "$WORK/no-koto"
cp "$WORK/bin/claude" "$WORK/no-koto/claude"
ln -s "$(command -v python3)" "$WORK/no-koto/python3"
ln -s /usr/bin/* /bin/* "$WORK/no-koto/" 2>/dev/null # a name in both is linked once
rm -f "$WORK/no-koto/koto"
cat >"$WORK/none.sh" <<NONE
koto probe >"$WORK/none.out" 2>&1 </dev/null
echo "exit \$?" >>"$WORK/none.out"
NONE
: >"$STUB_LOG"
OUT=$(STUB_RUN="$WORK/none.sh" HOME="$WORK/home" PATH="$WORK/no-koto" "$REPO/scripts/run-evals.sh" skill-a first 2>&1)
RC=$?
if grep -q "not found" "$WORK/none.out" && grep -q "^exit 127$" "$WORK/none.out"; then ok "without a koto installed, koto isn't found"
else not_ok "without a koto installed, koto isn't found" "$(cat "$WORK/none.out")"; fi
is "without a koto installed, no call is logged as right" "$(calls "$REPO_WORK")" "no koto"
expect_rc "a call with no koto installed isn't the expected call" 2

# --- a checkout under ~/.claude -------------------------------------------
fake_home="$WORK/claude-home"
mkdir -p "$fake_home/.claude/jobs/x/checkout/scripts"
cp "$SCRIPT_DIR/run-evals.sh" "$SCRIPT_DIR/classify-eval-session.py" "$SCRIPT_DIR/without-session-env.sh" \
  "$fake_home/.claude/jobs/x/checkout/scripts/"
for args in "skill-a" "--all"; do
  : >"$STUB_LOG"
  # shellcheck disable=SC2086
  OUT=$(HOME="$fake_home" PATH="$WORK/bin:$PATH" RUN_EVALS_PLUGINS_DIR="$WORK/plugins" \
    "$fake_home/.claude/jobs/x/checkout/scripts/run-evals.sh" $args 2>&1)
  RC=$?
  if [ "$RC" -eq 5 ] && [ ! -s "$STUB_LOG" ]; then ok "refuses $args from a checkout under ~/.claude"
  else not_ok "refuses $args from a checkout under ~/.claude (exit $RC)" "$OUT"; fi
done
expect_out "refusal is named" "REFUSED, CHECKOUT UNDER ~/.claude"

echo ""
echo "$pass passed, $fail failed"
[ "$fail" -eq 0 ]
