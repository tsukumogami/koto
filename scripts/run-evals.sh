#!/usr/bin/env bash
# run-evals.sh - Run skill evals using /skill-creator
#
# Usage:
#   scripts/run-evals.sh <skill-name> [<eval>...] Run one skill's evals, or the named ones
#   scripts/run-evals.sh --all                    Run evals for all skills
#   scripts/run-evals.sh --list                   List skills with evals
#   scripts/run-evals.sh --validate <skill>       Re-validate existing results
#   scripts/run-evals.sh --prep-only <skill> [<eval>...]
#                                                 Prepare workspace only (for /skill-creator)
#
# An <eval> is an eval's name in evals.json, or eval-<id> for one without a
# name. A name the skill doesn't have is refused before anything is created.
#
# Environment:
#   EVAL_MODEL  The model the nested session runs on, as `claude --model` takes
#               it (an alias or a full model ID), and with it the agents it
#               starts without naming another. Default: sonnet. It's always
#               passed, so the session doesn't take the host's default model.
#   EVAL_MAX_AGENTS
#               How many agents the nested session may have working at once, a
#               whole number of 1 or more. Default: 4. It is set as
#               CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS, past which Claude Code
#               refuses to start another agent, and the session is told the
#               number too. Claude Code before 2.1.217 doesn't know that
#               variable, so there the session is only asked. Of the settings
#               files, only settings managed for the whole machine can set
#               another value. Forks and resumed agents count towards the limit
#               but are never refused, and a claude that a shell command starts
#               isn't counted.
#   EVAL_EXTRA_INSTRUCTIONS
#               A text file with extra instructions for every agent the run
#               starts. Default: none. The script puts its text into the
#               session's prompt and asks the session to put the same text, word
#               for word, at the top of every agent's prompt. That is a request:
#               the session writes those prompts, and nothing enforces or checks
#               that the text is in them. The session is told to follow the text
#               too. The script refuses to start when the variable is set but
#               names no file, or the file is missing, unreadable or empty.
#   EVAL_KEEP_SCRATCH
#               1 keeps the run's temporary folder, with the evals' koto home in
#               it, and prints its path. Anything else removes the folder when
#               the session ends; a run that is killed leaves it behind.
# --prep-only, --validate and --list start no session, so they use none of these.
#
# Skills are discovered from plugins/*/skills/*/.
# Each skill's evals live at plugins/<plugin>/skills/<name>/evals/evals.json.
# Results go to plugins/<plugin>/skills/<name>/evals/workspace/iteration-<N>/.
# Beside the results, evals.json there holds the evals the run chose, which are
# the ones --validate checks (an iteration without the file is checked against
# the skill's whole suite), and run_header.txt holds what the run printed before
# its session: the model, commit, folder, uncommitted changes to tracked files,
# evals, limit and extra instructions. Untracked files aren't looked at.
# koto_calls.log has one line per call that reached the run's small koto (below):
# "right"; "hook" for a right call of the kind the koto-skills plugin's hooks
# make; "no koto" for a right call when none is installed; or "wrong:" and the
# names of the variables that didn't have the run's values. An iteration that
# --prep-only made has neither run_header.txt nor this log.
#
# An eval that can't be done without running koto says "calls_koto": true in
# evals.json; an eval without the field isn't expected to. Only a "right" line
# counts as such a call. The log belongs to the whole session, not to one agent
# or eval, so with several evals it only shows that some call came through.
#
# Exit codes:
#   0  Every chosen eval was graded, both its agents left output, every assertion
#      passed, and the log shows no refused koto call and lacks no expected one.
#      Without a log --validate can't check the calls: it says so and still
#      exits 0. Also a --prep-only or --list that worked
#   1  One or more assertions failed, whatever else is wrong (any ungraded eval
#      beside them is still listed, as "Also ungraded", any missing output under
#      "Missing outputs", and the koto calls are counted); also a usage error,
#      including an EVAL_MODEL that is not a model name, a bad EVAL_MAX_AGENTS,
#      an unusable EVAL_EXTRA_INSTRUCTIONS file and an unknown eval name
#   2  An eval produced no graded result (zero graded is never a pass), an agent
#      with or without the skill left no file with content in its outputs/,
#      a koto call was refused, no "right" koto call was logged although a chosen
#      eval has "calls_koto": true, --validate found no iteration or no evals to
#      check, or --all found no skill with evals or got a status it doesn't know
#   3  Missing prerequisites, including an unknown skill, a suite that defines no
#      evals, a run's files or folders that can't be made, and a TMPDIR whose
#      real path has a colon, which would split the session's PATH
#   4  The nested claude session did not execute (plan mode, every command
#      and write it tried was denied, or it ended in an error before running
#      anything), so the skill was never exercised
#   5  Refused: the checkout is under ~/.claude, where Claude Code denies writes
# --all exits with the most severe status any skill returned, in the order
# 5, 4, 3, 2, 1.
#
# The nested session runs from the repo root as
#   claude -p --model <EVAL_MODEL> --permission-mode acceptEdits \
#     --allowedTools Bash --add-dir <scratch> --session-id <new id> \
#     --settings <the env block session_env makes>
# The model is always passed, and the run header prints it.
# acceptEdits lets Write and Edit change files only under the repo root and the
# per-run scratch directory; the Bash allow rule lets the graders and the tier-2
# scenarios run commands. Any other tool that would prompt is denied, since a -p
# session has nobody to answer. The shell itself is not confined: a Bash command
# can write anywhere the user can. The session's stream-json transcript is kept
# as runner_session.jsonl in the iteration directory.
#
# When a session of this script runs plain koto, that koto uses a local throwaway
# store and none of the caller's koto credentials. Its settings go into the
# session's environment and into --settings, whose values win over those of the
# checkout's and the user's settings files. First on PATH is a small koto made
# for the run (write_guard), which starts the real one only when the names that
# choose a store have the run's values and no decider or authority is set. It
# doesn't see a koto called by its full path, or one found after PATH was changed
# or set anew, by an agent or a shell's start file, so "all right" in its log
# says nothing about such a call. The prompt asks agents to do neither, which is
# a request. If a settings file won over --settings after all, the small koto
# would refuse, unless that file sets PATH too: then it may not be found at all.
# koto still reads the caller's AWS key variables, which a local store doesn't
# use, and other koto names such as KOTO_RETENTION_* still reach it (session_env
# says which don't). An agent still runs as the caller and can reach their other
# logins, such as gh's.
#
# None of that holds for evals prepared with --prep-only. They run in your own
# Claude Code session, with no small koto and no throwaway store, so their koto
# uses your own store. --validate can't check their koto calls and says so when
# one was expected.
#
# Prerequisites: claude CLI, python3, skill-creator plugin installed

set -uo pipefail
# Note: no set -e; we handle errors explicitly for --all resilience

# The caller's koto settings could point an eval's koto at a real bucket; the
# session gets a koto root of its own below (session_env). KOTO_SESSIONS_BASE,
# which a koto gate sets, would move the sessions back out of that root.
# tests/script_koto_env.rs keeps this line.
for name in KOTO_HOME $(compgen -v KOTO_SESSION_) KOTO_SESSIONS_BASE; do unset "$name"; done

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
# RUN_EVALS_PLUGINS_DIR is a test seam for scripts/run-evals_test.sh, which
# pairs it with a stub claude. It moves skill discovery only: a real session
# still runs from REPO_ROOT, and its Write and Edit tools are confined to
# REPO_ROOT and the scratch dir, so a suite outside the repo would have those
# writes denied.
PLUGINS_DIR="${RUN_EVALS_PLUGINS_DIR:-$REPO_ROOT/plugins}"
CLASSIFIER="$SCRIPT_DIR/classify-eval-session.py"
PERMISSION_MODE="acceptEdits"
# Without --model the nested session would run on the host's settings default,
# which differs between machines and callers. The default is sonnet, the same
# default and the same EVAL_MODEL variable shirabe's eval runner uses; set
# EVAL_MODEL to run on another model.
DEFAULT_EVAL_MODEL="sonnet"
EVAL_MODEL="${EVAL_MODEL:-$DEFAULT_EVAL_MODEL}"

# A model name as `claude --model` takes it: an alias or a full ID. The pattern
# cannot start with -, so the value can never be read as an option.
check_eval_model() {
  case "$EVAL_MODEL" in
    ''|[!A-Za-z0-9]*|*[!A-Za-z0-9._:-]*)
      echo "Error: EVAL_MODEL must be a model name matching ^[A-Za-z0-9][A-Za-z0-9._:-]*\$"
      exit 1
      ;;
  esac
}

DEFAULT_EVAL_MAX_AGENTS=4
EVAL_MAX_AGENTS="${EVAL_MAX_AGENTS:-$DEFAULT_EVAL_MAX_AGENTS}"

# Claude Code ignores a limit that isn't a positive whole number in plain
# digits and uses its own, much higher default, so such a value is refused. The
# digits are listed because a range takes in other scripts' digits in some
# locales.
check_max_agents() {
  case "$EVAL_MAX_AGENTS" in
    ''|0*|*[!0123456789]*)
      echo "Error: EVAL_MAX_AGENTS must be a whole number in plain digits 0-9, matching ^[1-9][0-9]*\$"
      exit 1
      ;;
  esac
}

# Read the extra instructions into EXTRA_TEXT, which stays empty without them.
# Set but empty is refused too: a caller whose own variable came out empty meant
# to give some.
EXTRA_TEXT=""
read_extra_instructions() {
  [ -n "${EVAL_EXTRA_INSTRUCTIONS+set}" ] || return 0
  local file="$EVAL_EXTRA_INSTRUCTIONS" problem=""
  if [ -z "$file" ]; then
    problem="is set but names no file; unset it to run without extra instructions"
  elif [ ! -f "$file" ]; then
    problem="names '$file', but there is no such file"
  elif ! EXTRA_TEXT=$(cat -- "$file" 2>/dev/null); then
    problem="names '$file', which can't be read"
  elif [ -z "${EXTRA_TEXT//[[:space:]]/}" ]; then
    problem="names '$file', which is empty"
  fi
  if [ -n "$problem" ]; then
    echo "Error: EVAL_EXTRA_INSTRUCTIONS $problem"
    exit 1
  fi
}

# Prerequisite checks
command -v claude >/dev/null 2>&1 || { echo "Error: claude CLI not found"; exit 3; }
command -v python3 >/dev/null 2>&1 || { echo "Error: python3 not found"; exit 3; }

# Claude Code treats every path under ~/.claude as sensitive and denies Write
# and Edit there whatever the permission mode, so a session started from a
# checkout under it loses its eval outputs and grades a partial run. Refuse
# before starting one.
refuse_under_claude_home() {
  local claude_home root
  claude_home=$(cd "${HOME:-/nonexistent}/.claude" 2>/dev/null && pwd -P) || return 0
  root=$(cd "$REPO_ROOT" && pwd -P)
  case "$root/" in
    "$claude_home"/*)
      echo "Error: REFUSED, CHECKOUT UNDER ~/.claude"
      echo "  This checkout is at $root, inside $claude_home."
      echo "  Claude Code denies writes under ~/.claude whatever the permission mode,"
      echo "  so the eval session could not save its outputs or grades."
      echo "  Run the evals from a checkout outside ~/.claude."
      exit 5
      ;;
  esac
}

usage() {
  echo "Usage: $0 <skill-name> [<eval>...] | --all | --list | --validate <skill> | --prep-only <skill> [<eval>...]"
  echo ""
  echo "  <skill-name> [<eval>...]"
  echo "                     Run a skill's evals, or only the named ones (prep + execute + validate)"
  echo "  --all              Run evals for all skills that have evals/"
  echo "  --list             List skills that have evals"
  echo "  --validate <skill> Re-validate the latest iteration, against the evals its run chose"
  echo "  --prep-only <skill> [<eval>...]"
  echo "                     Prepare workspace only (use with /skill-creator in Claude Code)"
  echo ""
  echo "Environment:"
  echo "  EVAL_MODEL         Model for the nested claude session and its agents (default: $DEFAULT_EVAL_MODEL)"
  echo "  EVAL_MAX_AGENTS    Agents the session may have working at once (default: $DEFAULT_EVAL_MAX_AGENTS)."
  echo "                     Claude Code 2.1.217 and later refuses to start more; an older one is"
  echo "                     only asked. The comment at the top of this script lists the exceptions."
  echo "  EVAL_EXTRA_INSTRUCTIONS"
  echo "                     Text file whose content the session is asked to put, word for word, at"
  echo "                     the top of every agent's prompt; nothing enforces that it does"
  echo "                     (default: none)"
  echo "  EVAL_KEEP_SCRATCH  1 keeps the run's temporary folder and prints its path (default: removed)"
  echo ""
  echo "A run exits 2 when an eval has no grade, an agent, with or without the skill, left no output,"
  echo "a koto call was refused, or none was logged although an eval expects one. When an assertion"
  echo "failed as well, it exits 1."
  echo "The comment at the top of this script lists every exit code."
  exit 1
}

# Resolve a skill name to its directory under plugins/*/skills/<name>/.
# Returns the first match. Exits with error if not found.
resolve_skill_dir() {
  local skill_name="$1"
  for plugin_dir in "$PLUGINS_DIR"/*/; do
    local candidate="${plugin_dir%/}/skills/$skill_name"
    if [ -d "$candidate" ]; then
      echo "$candidate"
      return 0
    fi
  done
  echo "Error: skill '$skill_name' not found under $PLUGINS_DIR/*/skills/" >&2
  return 3
}

list_skills_with_evals() {
  local found=0
  for plugin_dir in "$PLUGINS_DIR"/*/; do
    local plugin_name
    plugin_name=$(basename "$plugin_dir")
    for skill_dir in "$plugin_dir"/skills/*/; do
      [ -d "$skill_dir" ] || continue
      local name
      name=$(basename "$skill_dir")
      if [ -f "$skill_dir/evals/evals.json" ]; then
        local count
        count=$(python3 -c "import json; print(len(json.load(open('$skill_dir/evals/evals.json'))['evals']))" 2>/dev/null || echo "?")
        echo "  $name ($count evals) [$plugin_name]"
        found=$((found + 1))
      fi
    done
  done
  if [ "$found" -eq 0 ]; then
    echo "  (no skills have evals)"
  fi
}

next_iteration() {
  local workspace="$1"
  local n=1
  while [ -d "$workspace/iteration-$n" ]; do
    n=$((n + 1))
  done
  echo "$n"
}

latest_iteration() {
  local workspace="$1"
  local n=0
  while [ -d "$workspace/iteration-$((n + 1))" ]; do
    n=$((n + 1))
  done
  echo "$n"
}

# choose_evals <skill> <evals-file> [<eval>...]: print the suite as JSON with
# only the named evals, in the suite's order, or all of them without names.
# Exits 64, listing the skill's evals, when it has none of that name.
choose_evals() {
  python3 - "$@" << 'PYEOF'
import json, sys

skill, path, wanted = sys.argv[1], sys.argv[2], sys.argv[3:]
with open(path) as f:
    data = json.load(f)
names = [ev.get("name", f"eval-{ev['id']}") for ev in data["evals"]]
unknown = [w for w in wanted if w not in names]
if unknown:
    listed = ", ".join(f"'{w}'" for w in unknown)
    print(f"Error: {skill} has no eval named {listed}. Its evals are:", file=sys.stderr)
    print("\n".join(f"  {n}" for n in names), file=sys.stderr)
    sys.exit(64)
if wanted:
    data["evals"] = [ev for ev, n in zip(data["evals"], names) if n in wanted]
json.dump(data, sys.stdout, indent=2)
PYEOF
}

# prep_skill_evals <skill> [<eval>...]
prep_skill_evals() {
  local skill_name="$1"
  shift
  local skill_dir
  skill_dir=$(resolve_skill_dir "$skill_name") || return $?
  local evals_file="$skill_dir/evals/evals.json"

  if [ ! -f "$evals_file" ]; then
    echo "Error: no evals found at $evals_file"
    return 3
  fi

  if [ ! -f "$skill_dir/SKILL.md" ]; then
    echo "Error: no SKILL.md found at $skill_dir/SKILL.md"
    return 3
  fi

  local eval_count
  eval_count=$(python3 -c "import json; print(len(json.load(open('$evals_file'))['evals']))" 2>/dev/null)
  # A suite with no evals would compare zero graded against zero expected and
  # pass, so it is refused before a session starts.
  if ! [ "${eval_count:-0}" -gt 0 ] 2>/dev/null; then
    echo "Error: $evals_file defines no evals (or is not valid JSON with an \"evals\" list)"
    return 3
  fi

  # Before the workspace is touched, so a refused name leaves nothing behind.
  local chosen choose_rc=0
  chosen=$(choose_evals "$skill_name" "$evals_file" "$@") || choose_rc=$?
  if [ "$choose_rc" -eq 64 ]; then
    return 1
  elif [ "$choose_rc" -ne 0 ]; then
    echo "Error: could not read the evals in $evals_file"
    return 3
  fi

  local workspace="$skill_dir/evals/workspace"
  mkdir -p "$workspace"

  local iteration
  iteration=$(next_iteration "$workspace")
  local iter_dir="$workspace/iteration-$iteration"
  local chosen_file="$iter_dir/evals.json"
  if ! mkdir "$iter_dir" || ! printf '%s\n' "$chosen" >"$chosen_file"; then
    echo "Error: could not write $chosen_file"
    return 3
  fi

  PREP_EVALS="all $eval_count"
  if [ $# -gt 0 ]; then
    local chosen_names
    chosen_names=$(eval_names "$chosen_file")
    PREP_EVALS="$(printf '%s\n' "$chosen_names" | wc -l | tr -d ' ') of $eval_count ($(printf '%s\n' "$chosen_names" | paste -sd ' ' -))"
  fi

  echo "=== Preparing evals for skill: $skill_name ==="
  echo "  Evals file: $evals_file"
  echo "  Eval count: $PREP_EVALS"
  echo "  Iteration: $iteration"
  echo "  Output: $iter_dir"
  echo ""

  if ! python3 << PYEOF
import json, os, shutil

with open("$chosen_file") as f:
    data = json.load(f)

iter_dir = "$iter_dir"
evals_dir = os.path.dirname("$evals_file")

for eval_item in data["evals"]:
    eval_id = eval_item["id"]
    eval_name = eval_item.get("name", f"eval-{eval_id}")
    prompt = eval_item["prompt"]

    eval_dir = os.path.join(iter_dir, eval_name)
    os.makedirs(os.path.join(eval_dir, "with_skill", "outputs"), exist_ok=True)
    os.makedirs(os.path.join(eval_dir, "without_skill", "outputs"), exist_ok=True)

    metadata = {
        "eval_id": eval_id,
        "eval_name": eval_name,
        "prompt": prompt,
        "assertions": eval_item.get("assertions", [])
    }
    with open(os.path.join(eval_dir, "eval_metadata.json"), "w") as f:
        json.dump(metadata, f, indent=2)

    # Copy fixture files to inputs/ if fixture_dir is specified
    fixture_dir_rel = eval_item.get("fixture_dir")
    if fixture_dir_rel:
        fixture_dir = os.path.join(evals_dir, fixture_dir_rel)
        if os.path.isdir(fixture_dir):
            inputs_dir = os.path.join(eval_dir, "inputs")
            if os.path.exists(inputs_dir):
                shutil.rmtree(inputs_dir)
            shutil.copytree(fixture_dir, inputs_dir)
            metadata["has_fixtures"] = True
            with open(os.path.join(eval_dir, "eval_metadata.json"), "w") as f:
                json.dump(metadata, f, indent=2)
            print(f"  Prepared: {eval_name} (with fixtures from {fixture_dir_rel})")
        else:
            print(f"  WARNING: fixture_dir not found: {fixture_dir}")
            print(f"  Prepared: {eval_name}")
    else:
        print(f"  Prepared: {eval_name}")

print(f"\nPrepared {len(data['evals'])} eval directories.")
PYEOF
  then
    echo "Error: could not prepare the eval workspace from $evals_file"
    return 3
  fi

  # Return values for callers, as globals: prep runs in the caller's shell, and
  # shared files would let two runs on one host read each other's values.
  PREP_ITER_DIR="$iter_dir"
  PREP_ITERATION="$iteration"
}

# Print what a run measures and how, before its session starts.
run_header() {
  local commit changed
  commit=$(git -C "$REPO_ROOT" rev-parse HEAD 2>/dev/null) || commit="unknown (git can't read one here)"
  echo "  Model: $EVAL_MODEL"
  echo "  Commit: $commit"
  echo "  Folder: $REPO_ROOT"
  if ! changed=$(git -C "$REPO_ROOT" status --porcelain --untracked-files=no 2>/dev/null); then
    echo "  Uncommitted changes: unknown"
  elif [ -z "$changed" ]; then
    echo "  Uncommitted changes: none in tracked files"
  else
    echo "  Uncommitted changes: yes, in $(printf '%s\n' "$changed" | wc -l | tr -d ' ') tracked file(s), so this run doesn't measure the commit alone"
  fi
  echo "  Evals: $PREP_EVALS"
  echo "  Agents at once: $EVAL_MAX_AGENTS"
  if [ -n "$EXTRA_TEXT" ]; then
    echo "  Extra instructions: $EVAL_EXTRA_INSTRUCTIONS (the session is asked to pass them on to every agent; not enforced)"
  else
    echo "  Extra instructions: none"
  fi
}

# Print the prompt's section with the extra instructions, or nothing without
# them.
extra_section() {
  [ -n "$EXTRA_TEXT" ] || return 0
  cat <<SECTION

EXTRA INSTRUCTIONS FOR EVERY AGENT:
The text between the BEGIN and END lines below holds for you and for every agent
of this run: with-skill agents, without-skill agents, graders and any other.
Put that text, word for word, at the top of the prompt of every agent you start,
before anything else in it. Don't shorten, reword or summarize it, and don't leave
it out of any prompt: an agent sees only the prompt you write for it.

--- BEGIN EXTRA INSTRUCTIONS ---
$EXTRA_TEXT
--- END EXTRA INSTRUCTIONS ---
SECTION
}

# Print $1 as one single-quoted word of sh.
sh_quote() { printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")"; }

# write_guard <file> <koto home> <sessions folder> <anchor> <log> <real koto>
# Write the koto that goes first on the session's PATH. The right values are
# written into the file, so a wrong environment can't change what it compares
# with. It never prints or logs a value.
write_guard() {
  {
    echo '#!/bin/sh'
    echo "run_evals_home=$(sh_quote "$2")"
    echo "run_evals_sessions=$(sh_quote "$3")"
    echo "run_evals_anchor=$(sh_quote "$4")"
    echo "run_evals_log=$(sh_quote "$5")"
    echo "run_evals_koto=$(sh_quote "$6")"
    cat <<'GUARD'
# Made by scripts/run-evals.sh for one run: starts koto only on that run's own
# throwaway store.
run_evals_wrong=""
wrong() { run_evals_wrong="${run_evals_wrong:+$run_evals_wrong, }$1"; }

# is_folder <path> <folder>: whether the absolute path leads to that folder,
# with links and .. resolved the way the system resolves them for koto. The dot
# keeps a newline at the end of a path from being dropped.
is_folder() {
  case "$1" in /*) ;; *) return 1 ;; esac
  [ "$(cd -P -- "$1" 2>/dev/null && pwd -P && echo .)" = "$2
." ]
}
is_folder "${KOTO_HOME-}" "$run_evals_home" || wrong KOTO_HOME
is_folder "${KOTO_SESSIONS_BASE-}" "$run_evals_sessions" || wrong KOTO_SESSIONS_BASE
[ "${KOTO_SESSION_BACKEND-}" = local ] || wrong KOTO_SESSION_BACKEND
# The koto-skills start hook sets both to the anchor of the eval's own session.
case "${KOTO_ANCHOR-}" in '' | "$run_evals_anchor") ;; *) wrong KOTO_ANCHOR ;; esac
case "${KOTO_DISPATCHER_ANCHOR-}" in '' | "$run_evals_anchor") ;; *) wrong KOTO_DISPATCHER_ANCHOR ;; esac
# Everything else that chooses a store, a decider or an authority must be unset
# or empty, which koto reads as unset. A name is printed only when it can't
# carry any other text.
run_evals_others=$(PATH=/usr/bin:/bin LC_ALL=C awk 'BEGIN {
  for (name in ENVIRON) {
    if (ENVIRON[name] == "" || name == "KOTO_SESSION_BACKEND") continue
    if (name !~ /^KOTO_(SESSION_|DECIDER|CLASSIFIER_|AUTHORITY$|DISPATCHER_PREFIX$)/) continue
    if (name !~ /^[A-Z0-9_]+$/) name = "odd name"
    printf "%s%s", (found++ ? ", " : ""), name
  }
}' </dev/null) || wrong "environment not readable"
[ -z "$run_evals_others" ] || wrong "$run_evals_others"

# The plugin's hooks call koto on their own, whatever the agents do, so their
# calls get a word of their own. The two commands are those that the hooks listed
# in plugins/koto-skills/hooks/hooks.json run; add one here when a hook gains it.
# An agent that runs one of the two itself isn't told apart from a hook, so its
# call isn't counted either, which can only make the check stricter. A hook that
# somebody registered in their own settings isn't known here: stop-workflows.sh,
# which the plugin ships but doesn't list there, runs koto workflows, and that
# still counts as an agent's call.
run_evals_line=right
case "${1-}|${2-}" in 'session|anchor' | 'wait|touch') run_evals_line=hook ;; esac
[ -n "$run_evals_koto" ] || run_evals_line="no koto"
[ -z "$run_evals_wrong" ] || run_evals_line="wrong: $run_evals_wrong"
if ! { printf '%s\n' "$run_evals_line" >>"$run_evals_log"; } 2>/dev/null; then
  echo "run-evals: koto wasn't started, because the call can't be logged" >&2
  exit 126
fi
if [ -n "$run_evals_wrong" ]; then
  echo "run-evals: koto wasn't started, because these don't have the run's values: $run_evals_wrong" >&2
  exit 126
fi
if [ -z "$run_evals_koto" ]; then
  echo "koto: not found" >&2
  exit 127
fi
# Set here too, since koto doesn't pass it on to the commands its gates start.
FLEET_EVENT_SINK=off
export FLEET_EVENT_SINK
exec "$run_evals_koto" "$@"
GUARD
  } >"$1" && chmod 755 "$1"
}

# session_env <scratch>: set SESSION_ENV to the NAME=value pairs the session
# starts with, and SESSION_SETTINGS to the text for --settings: the same pairs,
# and emptied the other koto names that choose a store, a decider or an
# authority, and KOTO_WORKFLOWS_DIR. An env block can't remove a name, but koto
# reads an empty one as unset. Other koto names still reach the session, among
# them KOTO_RETENTION_*, KOTO_REQUEST_STORE_*, KOTO_MACHINE_NAME, KOTO_RUN_MODE,
# KOTO_AGENT_ID and KOTO_WRITE_WINDOW: they choose no store and carry no
# credential.
#
# A KOTO_SESSION_* name that koto gains later has to be added to the empty ones
# and to CALLERS_NAMES in run-evals_test.sh; until then the guard refuses to
# start koto where a settings file sets it. Any other name that chooses koto's
# store, decider or authority has to be added in three places in two scripts:
# here, in the guard's pattern in write_guard and in without-session-env.sh; and
# in three lists: CALLERS_NAMES, the names tests/verification_map_env.rs tests
# (ANCHOR_NAMES has the anchors and the authority) and the names that
# .claude/shirabe-extensions/work-on.md says the script removes.
session_env() {
  SESSION_ENV=(
    "PATH=$1/bin:$PATH"
    "KOTO_HOME=$1/koto-home"
    # koto takes the sessions folder from here first, and from KOTO_HOME second.
    "KOTO_SESSIONS_BASE=$1/koto-home/sessions"
    "KOTO_SESSION_BACKEND=local"
    # The event sink is found through HOME, which stays the caller's.
    "FLEET_EVENT_SINK=off"
    "CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS=$EVAL_MAX_AGENTS"
  )
  local empty=(
    # bash reads this file before every command, so it could set the rest anew.
    BASH_ENV=
    KOTO_SESSION_CLOUD_ENDPOINT= KOTO_SESSION_CLOUD_BUCKET=
    KOTO_SESSION_CLOUD_REGION= KOTO_SESSION_CLOUD_PATH_STYLE=
    KOTO_SESSION_CLOUD_ACCESS_KEY= KOTO_SESSION_CLOUD_SECRET_KEY=
    KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS= KOTO_SESSION_CLOUD_FLOOR_WINDOW_SECS=
    KOTO_DECIDER= KOTO_DECIDER_API_KEY= KOTO_DECIDER_ENDPOINT= KOTO_CLASSIFIER_STABILITY=
    KOTO_ANCHOR= KOTO_DISPATCHER_ANCHOR= KOTO_DISPATCHER_PREFIX= KOTO_AUTHORITY=
    # Not a store, so the guard doesn't check it: where koto draws its pages.
    KOTO_WORKFLOWS_DIR=
  )
  SESSION_SETTINGS=$(python3 -c 'import json, sys
print(json.dumps({"env": dict(pair.split("=", 1) for pair in sys.argv[1:])}))' \
    "${SESSION_ENV[@]}" "${empty[@]}")
}

# prepare_koto <scratch> <session id> <log>: make the session's koto home, its
# environment, the guard and an empty log.
prepare_koto() {
  local real
  real=$(type -P koto) || real=""
  if [ -n "$real" ]; then
    # A relative PATH entry means another folder once the session has started.
    real="$(CDPATH='' cd -- "$(dirname -- "$real")" && pwd)/koto" || return 1
  fi
  mkdir "$1/koto-home" "$1/koto-home/sessions" "$1/bin" && : >"$3" \
    && write_guard "$1/bin/koto" "$1/koto-home" "$1/koto-home/sessions" "anchor-$2" "$3" "$real" \
    && session_env "$1"
}

# Name the koto sessions and anchors in the koto home of scratch folder $1.
name_koto_sessions() {
  local dir found=""
  echo ""
  echo "koto sessions and anchors in the temporary home:"
  for dir in "$1"/koto-home/sessions/*/; do
    [ -d "$dir" ] || continue
    found=1
    dir=${dir%/}
    printf '  %s\n' "${dir##*/}"
  done
  [ -n "$found" ] || echo "  none"
}

# run_skill_evals <skill> [<eval>...]
run_skill_evals() {
  local skill_name="$1"
  local skill_dir
  skill_dir=$(resolve_skill_dir "$skill_name") || return $?

  # Resolved here, since the session starts in another folder, where a relative
  # TMPDIR means something else, and the guard compares resolved paths. Checked
  # before anything is prepared, so a refusal leaves no iteration behind.
  local tmp
  tmp=$(CDPATH='' cd -- "${TMPDIR:-/tmp}" && pwd -P) || return 3
  case "$tmp" in
    *:*)
      echo "Error: the temporary folder's real path has a colon: $tmp"
      echo "  The run's own koto goes on PATH from there, and a colon would split it."
      echo "  Set TMPDIR to a folder without one."
      return 3
      ;;
  esac

  # Step 1: Prepare
  prep_skill_evals "$@" || return $?

  local iter_dir iteration
  iter_dir="$PREP_ITER_DIR"
  iteration="$PREP_ITERATION"
  # From here on the evals are the ones this run chose.
  local evals_file="$iter_dir/evals.json"

  # Step 2: Build tier-specific instructions for each eval
  local fixtures_bin="$skill_dir/evals/fixtures/bin"
  local tier_instructions
  tier_instructions=$(python3 << PYEOF
import json

with open("$evals_file") as f:
    data = json.load(f)

lines = []
for ev in data["evals"]:
    tier = ev.get("tier", 1)
    name = ev.get("name", f"eval-{ev['id']}")
    if tier == 2:
        scenario = ev.get("scenario", "")
        lines.append(f"- {name}: TIER 2 (execute) — set EVAL_SCENARIO={scenario}, prepend $fixtures_bin to PATH. "
                     f"Instruct agent: 'Execute the workflow. gh and koto are available on PATH.'")
    else:
        lines.append(f"- {name}: TIER 1 (plan_only) — "
                     f"Instruct agent: 'Read the skill file and describe the exact sequence of commands you would run. Do NOT execute any commands.'")

print("\n".join(lines))
PYEOF
)

  # Step 3: Run evals via claude -p with /skill-creator
  echo ""
  echo "Invoking claude with /skill-creator to run evals..."
  run_header | tee "$iter_dir/run_header.txt"
  echo "(this may take several minutes)"
  echo ""

  # The session's only writable places are the repo and this scratch dir (see
  # the header); it is its TMPDIR too, and goes away when the run ends
  # unless EVAL_KEEP_SCRATCH is 1.
  local scratch transcript="$iter_dir/runner_session.jsonl"
  local viewer="$iter_dir/review.html"
  scratch=$(mktemp -d "$tmp/run-evals.XXXXXX") || return 3

  local session_id koto_log
  koto_log="$(CDPATH='' cd -- "$iter_dir" && pwd)/koto_calls.log"
  if ! session_id=$(python3 -c 'import uuid; print(uuid.uuid4())') \
    || ! prepare_koto "$scratch" "$session_id" "$koto_log"; then
    echo "Error: could not prepare the koto home of the evals in $scratch"
    rm -rf "$scratch"
    return 3
  fi

  local claude_exit=0
  # No apostrophe in the text below: bash 3.2 would read it as an open quote.
  local prompt
  prompt="$(cat <<PROMPT
Invoke /skill-creator. You already have an existing skill with evals ready to run.

The skill is at: $skill_dir/SKILL.md
The evals to run are at: $evals_file
(paths in that file are relative to $skill_dir/evals)
The eval workspace is prepared at: $iter_dir

Run those evals and no others, even if the evals/evals.json of the skill has more.

Each eval directory in the workspace has:
- eval_metadata.json with the prompt and assertions
- with_skill/outputs/ (empty, for you to fill)
- without_skill/outputs/ (empty, for you to fill)
$(extra_section)

TIER-SPECIFIC INSTRUCTIONS:
Evals are split into two tiers. For each eval, apply the matching tier instruction below.

$tier_instructions

For tier 2 evals, before spawning the with-skill agent:
1. Set the EVAL_SCENARIO environment variable as specified above.
2. Prepend $fixtures_bin to PATH so the agent uses shimmed binaries.
These environment variables must be passed to the spawned agent process.

For tier 1 evals, the agent must NOT execute any commands. It should only read the
skill file and describe its planned execution sequence.

Have at most $EVAL_MAX_AGENTS agents at once, graders included. Start the next one when
one has finished; if starting one is refused because of the limit, wait and try again
rather than skipping it. This limit wins over any instruction to start all runs at once.

Follow the skill-creator workflow for running and evaluating test cases:
- Step 1: For each eval, spawn a with-skill agent (reads the skill SKILL.md then executes the prompt) and a without-skill baseline agent (same prompt, no skill). Save outputs to the respective outputs/ directories.
  - Every agent, with or without the skill, must leave at least one file that is not empty in its outputs/ directory. Tell each of them so, in the same words.
  - IMPORTANT: If eval_metadata.json contains "has_fixtures": true, an inputs/ directory exists alongside it with pre-defined artifact files. Before running the with-skill agent for that eval, treat those files as already present -- the skill should read them rather than improvising fixture content.
- Step 2: Grade each with-skill run against the assertions in eval_metadata.json. Write grading.json in each with_skill/ directory.
- Step 3: Capture timing data (total_tokens, duration_ms) to timing.json in each run directory.
- Step 4: Run the aggregation and generate the viewer to $viewer using --static mode.

Put every file you and your agents create inside the repository at $REPO_ROOT or
the scratch directory $scratch: the Write and Edit tools are denied anywhere
else, and your TMPDIR is the scratch directory. A koto the evals run keeps its
state there too (KOTO_HOME); gh keeps its own where it normally does.

Every agent must run koto as plain koto, which finds the one in $scratch/bin. Tell each
of them so. Keep that folder on PATH ahead of every other folder that has a koto, also
after prepending another one. Do not call koto by a full path, and do not change the
KOTO_ variables that are set: that koto refuses to start when they are changed. Report
such a refusal, and do not work around it.

This is iteration $iteration for the $skill_name skill.
PROMPT
)"
  # HOME stays the caller's, for claude's login, so koto needs a root of its
  # own to stay out of ~/.koto and any cloud backend set in its config.toml.
  # Two files that shells read before a command go first: one could set the
  # names again that the next script removes.
  (cd "$REPO_ROOT" && unset BASH_ENV CLAUDE_ENV_FILE \
    && TMPDIR="$scratch" bash "$SCRIPT_DIR/without-session-env.sh" env "${SESSION_ENV[@]}" \
      claude -p "$prompt" --model "$EVAL_MODEL" \
      --permission-mode "$PERMISSION_MODE" --allowedTools Bash --add-dir "$scratch" \
      --session-id "$session_id" --settings "$SESSION_SETTINGS" \
      --output-format stream-json --verbose >"$transcript") || claude_exit=$?
  # A log that is gone shows no call.
  [ -f "$koto_log" ] || : >"$koto_log"
  name_koto_sessions "$scratch"
  if [ "${EVAL_KEEP_SCRATCH:-}" = 1 ]; then
    echo "Kept the temporary folder: $scratch"
  else
    rm -rf "$scratch"
  fi
  echo ""

  python3 "$CLASSIFIER" result-text "$transcript"
  if [ "$claude_exit" -ne 0 ]; then
    echo ""
    echo "Warning: claude -p exited with status $claude_exit"
  fi

  # Step 4: Validate results
  echo ""
  echo "=== Validating results ==="
  local rc=0
  validate_results "$iter_dir" "$evals_file" || rc=$?

  # Step 4b: when nothing at all was graded, say whether the session ran. A
  # session that never executed gets its own exit so it can't be read as a
  # problem with the skill. Any grading.json on disk, even one validation
  # rejected, proves the session wrote files, so it keeps exit 2.
  if [ "$rc" -eq 2 ] && [ -z "$(find "$iter_dir" -path '*/with_skill/grading.json' -print -quit)" ]; then
    python3 "$CLASSIFIER" report "$transcript" "$PERMISSION_MODE" || {
      local verdict=$?
      [ "$verdict" -eq 4 ] && rc=4
    }
  fi

  if [ -f "$viewer" ]; then
    echo ""
    echo "Open the eval viewer:"
    echo "  xdg-open $viewer"
  fi
  return "$rc"
}

# Print the directory name prep gives each eval in evals.json, one per line.
eval_names() {
  python3 -c "
import json, sys
for ev in json.load(open(sys.argv[1]))['evals']:
    print(ev.get('name', 'eval-%s' % ev['id']))
" "$1" 2>/dev/null
}

# Whether an agent left output: a file with content, at any depth. An agent that
# never started leaves the empty directory prep made.
has_output() {
  [ -n "$(find "$1/outputs" -type f -size +0c -print 2>/dev/null | head -n 1)" ]
}

# Count the koto calls in log $1 into KOTO_RIGHT and KOTO_REFUSED, and print
# them beside those that count as neither. An iteration made before the log was
# kept, or with --prep-only, has none: then print whether $2, the number of evals
# that need a koto call, leaves something unchecked.
count_koto_calls() {
  local hook absent
  KOTO_RIGHT=0
  KOTO_REFUSED=0
  if [ ! -f "$1" ]; then
    if [ "$2" -gt 0 ]; then
      echo "  koto calls:     not logged in this iteration, so nobody checked whether koto was called, although an eval expects it"
    else
      echo "  koto calls:     not logged in this iteration"
    fi
    return 0
  fi
  KOTO_RIGHT=$(grep -c '^right$' "$1")
  KOTO_REFUSED=$(grep -c '^wrong: ' "$1")
  hook=$(grep -c '^hook$' "$1")
  absent=$(grep -c '^no koto$' "$1")
  if [ $((KOTO_RIGHT + KOTO_REFUSED + hook + absent)) -eq 0 ]; then
    echo "  koto calls:     no koto call was logged"
  else
    echo "  koto calls:     $KOTO_RIGHT right, $KOTO_REFUSED wrong and refused, $hook like the plugin's hooks make, $absent with no koto installed"
  fi
}

# How many evals in evals.json $1 can't be done without running koto.
evals_calling_koto() {
  python3 -c "
import json, sys
print(sum(1 for ev in json.load(open(sys.argv[1]))['evals'] if ev.get('calls_koto')))
" "$1"
}

validate_results() {
  local iter_dir="$1"
  local evals_file="$2"
  # Grades are looked up by the evals evals.json defines, never by whatever
  # directories exist, so a stray graded directory can't stand in for an eval
  # that went ungraded.
  local names=()
  local line
  while IFS= read -r line; do names+=("$line"); done < <(eval_names "$evals_file")
  local expected_count=${#names[@]}
  # Zero expected would let zero graded pass.
  if [ "$expected_count" -eq 0 ]; then
    echo "  NO EVALS EXPECTED: $evals_file defines no evals, so nothing can be graded."
    return 2
  fi
  local graded=0
  local missing_outputs=()
  local missing_grading=()
  local total_assertions=0
  local passed_assertions=0
  local failed_assertions=0

  local name side
  for name in "${names[@]}"; do
    local eval_dir="$iter_dir/$name"

    for side in with_skill without_skill; do
      has_output "$eval_dir/$side" || missing_outputs+=("$name/$side")
    done

    # Check grading exists and tally
    # Only with_skill is graded against assertions; without_skill is the baseline
    if [ -f "$eval_dir/with_skill/grading.json" ]; then
      graded=$((graded + 1))
      local counts
      counts=$(python3 -c "
import json
with open('$eval_dir/with_skill/grading.json') as f:
    g = json.load(f)
# Handle both formats: {expectations: [...]} and bare [...]
exps = g if isinstance(g, list) else g.get('expectations', [])
p = sum(1 for e in exps if e.get('passed') is True)
print(f'{len(exps)} {p}')
" 2>/dev/null || echo "0 0")
      local total passed
      total=$(echo "$counts" | cut -d' ' -f1)
      passed=$(echo "$counts" | cut -d' ' -f2)
      # A grading.json with no gradable expectations (empty or unreadable)
      # graded nothing.
      if [ "$total" -eq 0 ]; then
        graded=$((graded - 1))
        missing_grading+=("$name (grading.json holds no expectations)")
      fi
      total_assertions=$((total_assertions + total))
      passed_assertions=$((passed_assertions + passed))
      failed_assertions=$((failed_assertions + total - passed))
    else
      missing_grading+=("$name")
    fi
  done

  echo "  Evals expected: $expected_count"
  echo "  Evals graded:   $graded"
  echo "  Assertions:     $passed_assertions/$total_assertions passed"
  local koto_log="$iter_dir/koto_calls.log" calling
  calling=$(evals_calling_koto "$evals_file") || return 2
  count_koto_calls "$koto_log" "$calling"

  if [ ${#missing_outputs[@]} -gt 0 ]; then
    echo ""
    echo "  Missing outputs:"
    for m in "${missing_outputs[@]}"; do
      echo "    - $m"
    done
  fi

  if [ ${#missing_grading[@]} -gt 0 ]; then
    echo ""
    echo "  Missing grading:"
    for m in "${missing_grading[@]}"; do
      echo "    - $m"
    done
  fi

  if [ "$failed_assertions" -gt 0 ]; then
    echo ""
    echo "  FAILED ASSERTIONS: $failed_assertions"
    local ename
    for ename in "${names[@]}"; do
      local gfile="$iter_dir/$ename/with_skill/grading.json"
      [ -f "$gfile" ] || continue
      python3 -c "
import json
with open('$gfile') as f:
    g = json.load(f)
exps = g if isinstance(g, list) else g.get('expectations', [])
for e in exps:
    if e.get('passed') is not True:
        print(f'    [$ename] FAIL: {e.get(\"text\", \"unknown\")}')
        if e.get('evidence'):
            print(f'           {e[\"evidence\"]}')
" 2>/dev/null
    done
    # Failed assertions decide the status; an ungraded eval beside them is
    # still named so it isn't lost.
    if [ "$graded" -lt "$expected_count" ]; then
      echo "  Also ungraded: only $graded of the $expected_count evals produced a grade."
    fi
    return 1
  fi

  # Every expected eval must carry a grade. Zero graded, or some graded and
  # some not, is never a pass.
  if [ "$graded" -lt "$expected_count" ]; then
    echo ""
    if [ "$graded" -eq 0 ]; then
      echo "  NO EVALS GRADED: none of the $expected_count evals produced a grade."
    else
      echo "  UNGRADED EVALS: only $graded of the $expected_count evals produced a grade."
    fi
    echo "  Check the workspace: $iter_dir"
    return 2
  fi

  # A grade alone doesn't show that both agents ran: without the baseline there
  # is nothing to compare with.
  if [ ${#missing_outputs[@]} -gt 0 ]; then
    echo ""
    echo "  MISSING OUTPUTS: ${#missing_outputs[@]} of the $((2 * expected_count)) expected outputs are missing, so this isn't a pass."
    echo "  Check the workspace: $iter_dir"
    return 2
  fi

  if [ "$KOTO_REFUSED" -gt 0 ]; then
    echo ""
    echo "  KOTO CALLS REFUSED: $KOTO_REFUSED koto calls didn't have the run's own store settings, so this isn't a pass."
    echo "  What was wrong with each is in $koto_log"
    return 2
  fi
  if [ -f "$koto_log" ] && [ "$KOTO_RIGHT" -eq 0 ] && [ "$calling" -gt 0 ]; then
    echo ""
    echo "  NO KOTO CALL LOGGED: no koto call was logged although one was expected, so this isn't a pass."
    echo "  Calls like the plugin's hooks make, and calls with no koto installed, don't count."
    return 2
  fi

  echo ""
  echo "  All assertions passed."
  return 0
}

# Main
if [ $# -eq 0 ]; then
  usage
fi

case "$1" in
  --list)
    echo "Skills with evals:"
    list_skills_with_evals
    ;;
  --all)
    if [ $# -gt 1 ]; then
      echo "Error: --all runs every eval of every skill; name evals with $0 <skill-name> <eval>..."
      exit 1
    fi
    refuse_under_claude_home
    check_eval_model
    check_max_agents
    read_extra_instructions
    failed_skills=()
    ungraded_skills=()
    prereq_skills=()
    not_executed_skills=()
    other_skills=()
    ran=0
    for plugin_dir in "$PLUGINS_DIR"/*/; do
      for skill_dir in "$plugin_dir"/skills/*/; do
        [ -d "$skill_dir" ] || continue
        name=$(basename "$skill_dir")
        if [ -f "$skill_dir/evals/evals.json" ]; then
          ran=$((ran + 1))
          # Capture the status before testing it: inside `if ! cmd; then`,
          # $? is the negation's status, always 0.
          run_skill_evals "$name"
          rc=$?
          case "$rc" in
            0) ;;
            1) failed_skills+=("$name") ;;
            2) ungraded_skills+=("$name") ;;
            3) prereq_skills+=("$name") ;;
            4) not_executed_skills+=("$name") ;;
            *) other_skills+=("$name (exit $rc)") ;;
          esac
          echo ""
        fi
      done
    done
    echo "=== Summary ==="
    [ "$ran" -gt 0 ] || echo "  No skill under $PLUGINS_DIR has evals, so nothing was graded."
    [ ${#failed_skills[@]} -gt 0 ] && echo "  Failed assertions: ${failed_skills[*]}"
    [ ${#ungraded_skills[@]} -gt 0 ] && echo "  Ungraded evals, missing outputs, or koto calls refused or missing: ${ungraded_skills[*]}"
    [ ${#prereq_skills[@]} -gt 0 ] && echo "  Missing prerequisites: ${prereq_skills[*]}"
    [ ${#not_executed_skills[@]} -gt 0 ] && echo "  Nested session did not execute: ${not_executed_skills[*]}"
    [ ${#other_skills[@]} -gt 0 ] && echo "  Unexpected runner status: ${other_skills[*]}"
    [ ${#not_executed_skills[@]} -gt 0 ] && exit 4
    [ ${#prereq_skills[@]} -gt 0 ] && exit 3
    [ ${#ungraded_skills[@]} -gt 0 ] || [ ${#other_skills[@]} -gt 0 ] || [ "$ran" -eq 0 ] && exit 2
    [ ${#failed_skills[@]} -gt 0 ] && exit 1
    echo "  All skills passed."
    exit 0
    ;;
  --prep-only)
    if [ $# -lt 2 ]; then
      echo "Usage: $0 --prep-only <skill-name> [<eval>...]"
      exit 1
    fi
    prep_skill_evals "${@:2}" || exit $?
    skill_dir=$(resolve_skill_dir "$2")
    iter_dir="$PREP_ITER_DIR"
    echo ""
    echo "Workspace ready. To run evals interactively:"
    echo "  Use /skill-creator in Claude Code with this workspace: $iter_dir"
    echo "  Skill path: $skill_dir/SKILL.md"
    echo "  A koto that those evals run uses your own store: only a run of this script gives it a throwaway one."
    echo ""
    echo "To validate results after running:"
    echo "  $0 --validate $2"
    ;;
  --validate)
    if [ $# -lt 2 ]; then
      echo "Usage: $0 --validate <skill-name>"
      exit 1
    fi
    if [ $# -gt 2 ]; then
      echo "Error: --validate takes no eval names: it checks the evals its run chose"
      exit 1
    fi
    skill_name="$2"
    skill_dir=$(resolve_skill_dir "$skill_name") || exit $?
    workspace="$skill_dir/evals/workspace"
    iteration=$(latest_iteration "$workspace")
    if [ "$iteration" -eq 0 ]; then
      echo "Error: no iterations found in $workspace"
      exit 2
    fi
    iter_dir="$workspace/iteration-$iteration"
    echo "=== Validating iteration $iteration for $skill_name ==="
    # Both files are missing from an iteration made before they were kept, and
    # run_header.txt from a --prep-only one too.
    if [ -f "$iter_dir/run_header.txt" ]; then cat "$iter_dir/run_header.txt"; fi
    evals_file="$iter_dir/evals.json"
    [ -f "$evals_file" ] || evals_file="$skill_dir/evals/evals.json"
    validate_results "$iter_dir" "$evals_file"
    exit $?
    ;;
  --help|-h)
    usage
    ;;
  *)
    refuse_under_claude_home
    check_eval_model
    check_max_agents
    read_extra_instructions
    run_skill_evals "$@"
    exit $?
    ;;
esac
