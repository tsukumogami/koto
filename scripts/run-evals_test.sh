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
#
# The stub also stands in for a koto an eval runs: it opens a session and
# writes a compiled template where koto's own rules put them, so the cases
# about the caller's store need neither koto nor a model.
#
# Usage: scripts/run-evals_test.sh

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
# The runner's default model is under test, so a caller's EVAL_MODEL must not
# leak in; the cases that set one do it themselves.
unset EVAL_MODEL

pass=0
fail=0
ok() { pass=$((pass + 1)); echo "ok   $1"; }
not_ok() { fail=$((fail + 1)); echo "FAIL $1"; [ -n "${2:-}" ] && echo "$2" | sed 's/^/     /'; }

# --- the stub claude ---------------------------------------------------------
mkdir -p "$WORK/bin"
cat >"$WORK/bin/claude" <<'STUB'
#!/usr/bin/env python3
import json, os, re, sys

args = sys.argv[1:]
prompt = args[args.index("-p") + 1] if "-p" in args else ""
skill = re.search(r"for the (\S+) skill", prompt).group(1)
iter_dir = re.search(r"The eval workspace is prepared at: (\S+)", prompt).group(1)
modes = dict(p.split(":") for p in os.environ.get("STUB_MODES", "").split(",") if p)
mode = modes.get(skill, "pass")

with open(os.environ["STUB_LOG"], "a") as log:
    log.write(json.dumps({"skill": skill, "argv": args, "cwd": os.getcwd(),
                          "tmpdir": os.environ.get("TMPDIR"),
                          "tmpdir_exists": os.path.isdir(os.environ.get("TMPDIR", ""))}) + "\n")

# Where koto keeps a session and its compiled template under `env`, by the
# rules in koto-session-reader (resolve_sessions_dir, resolve_koto_root) and
# src/cache.rs: a set KOTO_SESSIONS_BASE wins even when it is empty, an empty
# KOTO_HOME counts as unset.
def koto_paths(env):
    root = env.get("KOTO_HOME") or os.path.join(env["HOME"], ".koto")
    sessions = env.get("KOTO_SESSIONS_BASE", os.path.join(root, "sessions"))
    if env.get("KOTO_HOME"):
        cache = os.path.join(root, "cache")
    else:
        cache = os.path.join(env.get("XDG_CACHE_HOME") or os.path.join(env["HOME"], ".cache"), "koto")
    return {"root": root, "sessions": sessions, "cache": cache}

def open_session(env, name):
    paths = koto_paths(env)
    for parent in (paths["sessions"], paths["cache"]):
        os.makedirs(os.path.join(parent, name))
    return paths

# The names scripts/without-session-env.sh removes.
CLEARED = re.compile(r"KOTO_SESSIONS_BASE|KOTO_SESSION_.*|KOTO_ANCHOR|KOTO_DISPATCHER_ANCHOR|KOTO_AUTHORITY"
                     r"|CLAUDE_CODE_SESSION_ID|KOTO_WORKFLOWS_DIR|KOTO_TICK_SESSION|KOTO_WORKFLOWS_HOST_SESSION"
                     r"|KOTO_DECIDER|KOTO_DECIDER_API_KEY|KOTO_DECIDER_ENDPOINT")

if "STUB_STORE_LOG" in os.environ:
    # Claude Code writes the env block of its settings over the environment it
    # started with, and --settings outranks user, project and local settings.
    # STUB_SETTINGS_ENV is the env block of those lower files.
    settings = json.loads(args[args.index("--settings") + 1]) if "--settings" in args else {}
    lower = json.loads(os.environ["STUB_SETTINGS_ENV"])
    tool_env = {**os.environ, **lower, **settings.get("env", {})}
    with open(os.environ["STUB_STORE_LOG"], "w") as log:
        json.dump({"cleared_names_seen": sorted(n for n in os.environ if CLEARED.fullmatch(n)),
                   "scripts_to_source": sorted(n for n in ("BASH_ENV", "CLAUDE_ENV_FILE")
                                               if n in os.environ or tool_env.get(n)),
                   "home": os.environ["HOME"],
                   "process": open_session(os.environ, "eval-from-process-env"),
                   "tools": open_session(tool_env, "eval-from-settings-env"),
                   "tools_backend": tool_env.get("KOTO_SESSION_BACKEND", ""),
                   "tools_reach_cloud": sorted(n for n in tool_env
                                               if n.startswith("KOTO_SESSION_CLOUD_") and tool_env[n])}, log)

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
        with open(os.path.join(base, side, "outputs", "out.md"), "w") as f:
            f.write("output\n")
    if mode == "none" or (mode == "partial" and i > 0):
        continue
    exps = [] if mode == "empty" else [
        {"text": "does the thing", "passed": not (mode == "fail" and i == 0), "evidence": "stub"}]
    with open(os.path.join(base, "with_skill", "grading.json"), "w") as f:
        json.dump({"expectations": exps}, f)
emit({"type": "result", "subtype": "success", "result": f"stub session for {skill} ({mode}) done"})
STUB
chmod +x "$WORK/bin/claude"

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
if [ "$(logged cwd)" = "$(cd "$SCRIPT_DIR/.." && pwd -P)" ]; then
  ok "session runs from the repo root"
else not_ok "session runs from the repo root" "$LOG"; fi
if [ -s "$(find "$WORK/plugins/stub-plugin/skills/skill-a/evals/workspace" -name runner_session.jsonl | sort | tail -n1)" ]; then
  ok "transcript is kept in the iteration directory"
else not_ok "transcript is kept in the iteration directory"; fi

# --- the koto store ----------------------------------------------------------
# The caller's shell selects the cloud backend at a made-up endpoint, a koto
# home, a sessions folder and a cache, and holds every other name
# scripts/without-session-env.sh clears. A lower settings file sets the store
# variables again, and so does the script BASH_ENV and CLAUDE_ENV_FILE name.
# None of them may reach what an eval's koto uses.
caller="$WORK/caller"
mkdir -p "$caller/koto-home" "$caller/sessions" "$caller/xdg" "$caller/settings-home" "$caller/settings-sessions"
printf 'export KOTO_HOME=%q KOTO_SESSIONS_BASE=%q\n' "$caller/koto-home" "$caller/sessions" >"$caller/env.sh"
export STUB_STORE_LOG="$WORK/store.json"
STUB_SETTINGS_ENV=$(python3 -c 'import json,sys
c = sys.argv[1]
print(json.dumps({"BASH_ENV": c + "/env.sh", "KOTO_HOME": c + "/settings-home", "KOTO_SESSIONS_BASE": c + "/settings-sessions",
  "KOTO_SESSION_BACKEND": "cloud", "KOTO_SESSION_CLOUD_ENDPOINT": "https://store.invalid",
  "KOTO_SESSION_CLOUD_BUCKET": "made-up", "KOTO_SESSION_CLOUD_REGION": "made-up",
  "KOTO_SESSION_CLOUD_ACCESS_KEY": "made-up", "KOTO_SESSION_CLOUD_SECRET_KEY": "made-up"}))' "$caller")
export STUB_SETTINGS_ENV
: >"$WORK/stub.log"
OUT=$(env HOME="$WORK/home" PATH="$WORK/bin:$PATH" STUB_MODES="skill-a:pass" STUB_LOG="$WORK/stub.log" \
  RUN_EVALS_PLUGINS_DIR="$WORK/plugins" XDG_CACHE_HOME="$caller/xdg" \
  KOTO_HOME="$caller/koto-home" KOTO_SESSIONS_BASE="$caller/sessions" \
  KOTO_SESSION_BACKEND=cloud KOTO_SESSION_CLOUD_ENDPOINT=https://store.invalid \
  KOTO_SESSION_CLOUD_BUCKET=made-up KOTO_SESSION_CLOUD_ACCESS_KEY=made-up KOTO_SESSION_CLOUD_SECRET_KEY=made-up \
  BASH_ENV="$caller/env.sh" CLAUDE_ENV_FILE="$caller/env.sh" \
  KOTO_ANCHOR=x KOTO_DISPATCHER_ANCHOR=x KOTO_AUTHORITY=x CLAUDE_CODE_SESSION_ID=x KOTO_WORKFLOWS_DIR=x \
  KOTO_TICK_SESSION=x KOTO_WORKFLOWS_HOST_SESSION=x KOTO_DECIDER=x KOTO_DECIDER_API_KEY=x KOTO_DECIDER_ENDPOINT=x \
  "$SCRIPT_DIR/run-evals.sh" skill-a 2>&1)
RC=$?
unset STUB_SETTINGS_ENV STUB_STORE_LOG
STORE=$(cat "$WORK/store.json" 2>/dev/null)
# store <expr>: prints a Python expression over the stub's record, `s`.
store() { python3 -c 'import json,sys; s = json.loads(sys.argv[1]); print(eval(sys.argv[2]))' "$STORE" "$1"; }
expect_rc "a run from a shell set to the cloud backend passes" 0
if [ "$(store 's["cleared_names_seen"]')" = "[]" ]; then ok "the session sees none of the caller's store variables"
else not_ok "the session sees none of the caller's store variables" "$STORE"; fi
if [ -n "$STORE" ] && [ -z "$(find "$caller" "$WORK/home/.koto" "$WORK/home/.cache" -name 'eval-from-process-env' 2>/dev/null)" ]; then
  ok "a koto session an eval opens is not in the caller's store, home or cache"
else not_ok "a koto session an eval opens is not in the caller's store, home or cache" "$STORE"; fi
if [ -n "$STORE" ] && [ -z "$(find "$caller" "$WORK/home/.koto" "$WORK/home/.cache" -name 'eval-from-settings-env' 2>/dev/null)" ]; then
  ok "a lower settings file's env doesn't put the caller's store back"
else not_ok "a lower settings file's env doesn't put the caller's store back" "$STORE"; fi
if [ "$(store 's["tools_backend"]')" = local ] && [ "$(store 's["tools_reach_cloud"]')" = "[]" ]; then
  ok "a lower settings file's env doesn't select the cloud backend or name a bucket"
else not_ok "a lower settings file's env doesn't select the cloud backend or name a bucket" "$STORE"; fi
SCRATCH=$(python3 -c 'import json,sys; print(json.loads(open(sys.argv[1]).readline())["tmpdir"])' "$WORK/stub.log")
if [ "$(store 's["process"] == s["tools"]')" = True ] \
   && [ "$(store "all(p.startswith('$SCRATCH/') for p in s['tools'].values())")" = True ] \
   && [ ! -e "$SCRATCH" ]; then
  ok "the koto home is in the scratch dir and goes away with it"
else not_ok "the koto home is in the scratch dir and goes away with it" "$STORE"; fi
if [ "$(store 's["home"]')" = "$WORK/home" ]; then ok "HOME is left alone, so sign-in and plugins are found as before"
else not_ok "HOME is left alone, so sign-in and plugins are found as before" "$STORE"; fi
if [ "$(store 's["scripts_to_source"]')" = "[]" ]; then ok "the session's shells get no script of the caller's to source"
else not_ok "the session's shells get no script of the caller's to source" "$STORE"; fi
expect_out "the run says which settings it can't override" "[Mm]anaged settings.*CLAUDE_ENV_FILE"
expect_out "the run says a shell startup file can override it too" "zshenv"

# koto takes a relative KOTO_HOME against each process's own directory, so the
# home has to be absolute even when TMPDIR isn't.
mkdir -p "$WORK/rel/tmp"
OUT=$(cd "$WORK/rel" && env HOME="$WORK/home" PATH="$WORK/bin:$PATH" STUB_MODES="skill-a:pass" STUB_LOG="$WORK/stub.log" \
  STUB_STORE_LOG="$WORK/rel.json" STUB_SETTINGS_ENV='{}' RUN_EVALS_PLUGINS_DIR="$WORK/plugins" TMPDIR=tmp \
  "$SCRIPT_DIR/run-evals.sh" skill-a 2>&1)
RC=$?
STORE=$(cat "$WORK/rel.json" 2>/dev/null)
if [ "$RC" -eq 0 ] && [ "$(store 's["process"]["root"].startswith("/") and s["process"] == s["tools"]')" = True ] \
   && [ -z "$(ls -A "$WORK/rel/tmp")" ]; then
  ok "a relative TMPDIR still gives an absolute koto home"
else not_ok "a relative TMPDIR still gives an absolute koto home" "$STORE"; fi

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
expect_out "--all names the ungraded skill" "Ungraded evals: skill-b"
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
expect_out "--all lists both causes (ungraded)" "Ungraded evals: skill-b"

# --- modes that start no session ------------------------------------------
run_runner "" --prep-only skill-a
if [ "$RC" -eq 0 ] && [ ! -s "$STUB_LOG" ]; then ok "--prep-only starts no session"
else not_ok "--prep-only starts no session" "$OUT"; fi
# --validate reads the latest iteration, which the --prep-only run just above
# created and left ungraded.
run_runner "" --validate skill-a
if [ ! -s "$STUB_LOG" ] && [ "$RC" -eq 2 ]; then ok "--validate starts no session and fails an ungraded iteration"
else not_ok "--validate starts no session and fails an ungraded iteration (exit $RC)" "$OUT"; fi

# --- a checkout under ~/.claude -------------------------------------------
fake_home="$WORK/claude-home"
mkdir -p "$fake_home/.claude/jobs/x/checkout/scripts"
cp "$SCRIPT_DIR/run-evals.sh" "$SCRIPT_DIR/classify-eval-session.py" "$fake_home/.claude/jobs/x/checkout/scripts/"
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
