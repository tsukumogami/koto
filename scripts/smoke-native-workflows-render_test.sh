#!/usr/bin/env bash
# Tests how scripts/smoke-native-workflows-render.sh gets to the /workflows
# screen, with stand-ins for claude, tmux and koto. No Claude Code is started,
# and nothing here shows what a real one draws: the screens below are the
# texts the script looks for, laid out as Claude Code 2.1.316 and 2.1.358 were
# seen to show them.
#
# The tmux stand-in keeps one screen's state in files. When the trust question
# is answered with yes it runs the SessionStart hook from the --settings file,
# as Claude Code does, and it lists the entries the koto stand-in wrote.
#
# Usage: bash scripts/smoke-native-workflows-render_test.sh
# Exit status: 0 when every case passes, 1 otherwise. Needs python3.
set -euo pipefail
for name in KOTO_HOME $(compgen -v KOTO_SESSION_); do unset "$name"; done

here="$(cd "$(dirname "$0")" && pwd)"
script="$here/smoke-native-workflows-render.sh"
work="$(mktemp -d "${TMPDIR:-/tmp}/smoke-render-test.XXXXXX")"
trap 'rm -rf -- "${work:?}"' EXIT
mkdir "$work/bin"

cat >"$work/bin/claude" <<'EOF'
#!/usr/bin/env bash
# Only --version is ever run; the tmux stand-in plays the session.
[ "${1:-}" = "--version" ] || exit 99
echo "2.1.999 (Claude Code)"
EOF

cat >"$work/bin/koto" <<'EOF'
#!/usr/bin/env bash
case "$1" in
  workflows) printf '%s' "$4" >"$STUB/dir" ;;
  next)
    mkdir -p "$(cat "$STUB/dir")"
    echo '{"workflowName": "koto stand-in entry"}' >"$(cat "$STUB/dir")/koto-1.json"
    ;;
esac
EOF

# STUB: the state directory. STUB_KEYS: the keys that move the trust pointer.
# STUB_FOOTER: the line under the prompt box. $STUB/keys logs every key sent.
cat >"$work/bin/tmux" <<'EOF'
#!/usr/bin/env bash
state() { cat "$STUB/state"; }
while [ "$#" -gt 0 ]; do
  case "$1" in
    -L | -f) shift 2 ;;
    *) break ;;
  esac
done
command="$1"
shift
case "$command" in
  new-session)
    while [ "$#" -gt 0 ]; do
      case "$1" in
        --session-id) printf '%s' "$2" >"$STUB/uuid" ;;
        --settings) printf '%s' "$2" >"$STUB/settings" ;;
      esac
      shift
    done
    echo trust-no >"$STUB/state"
    ;;
  capture-pane)
    case "$(state)" in
      trust-no) printf ' \xe2\x9d\xaf No, exit\n   Yes, I trust this folder\n' ;;
      trust-yes) printf '   No, exit\n \xe2\x9d\xaf Yes, I trust this folder\n' ;;
      prompt) printf '\xe2\x9d\xaf\n  %s\n' "$STUB_FOOTER" ;;
      typed) printf '\xe2\x9d\xaf /workflows\n  Browse running and completed workflows\n' ;;
      panel)
        echo 'Dynamic workflows'
        python3 - "$HOME/.claude/projects/p/$(cat "$STUB/uuid")/workflows" <<'PY'
import glob, json, sys
names = [json.load(open(f))["workflowName"] for f in glob.glob(sys.argv[1] + "/*.json")]
print("\n".join(names) or "No dynamic workflows yet")
PY
        ;;
    esac
    ;;
  send-keys)
    key="${!#}"
    [ "$key" != $'\r' ] || key=Enter
    echo "$key" >>"$STUB/keys"
    case "$(state) $key" in
      "trust-no j" | "trust-no Down")
        case " $STUB_KEYS " in *" $key "*) echo trust-yes >"$STUB/state" ;; esac
        ;;
      "trust-yes Enter")
        echo prompt >"$STUB/state"
        uuid="$(cat "$STUB/uuid")"
        hook="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["hooks"]["SessionStart"][0]["hooks"][0]["command"])' "$(cat "$STUB/settings")")"
        printf '{"session_id":"%s","transcript_path":"%s"}' "$uuid" "$HOME/.claude/projects/p/$uuid.jsonl" \
          | sh -c "$hook" >/dev/null
        ;;
      "prompt /workflows") echo typed >"$STUB/state" ;;
      "typed Enter") echo panel >"$STUB/state" ;;
    esac
    ;;
esac
exit 0
EOF
chmod +x "$work/bin/claude" "$work/bin/koto" "$work/bin/tmux"

SHORTCUTS='? for shortcuts'
MODE='auto mode on (shift+tab to cycle)'

# start <case> <keys> <footer> [script options] : runs the script in the
# background on a home and a state of its own.
start() {
  local dir="$work/$1" keys="$2" footer="$3"
  shift 3
  mkdir -p "$dir/state" "$dir/tmp" "$dir/home/.claude/projects/p"
  : >"$dir/state/keys"
  (
    code=0
    env -u CLAUDE_CONFIG_DIR HOME="$dir/home" TMPDIR="$dir/tmp" PATH="$work/bin:$PATH" \
      STUB="$dir/state" STUB_KEYS="$keys" STUB_FOOTER="$footer" \
      bash "$script" --koto "$work/bin/koto" "$@" >"$dir/out" 2>&1 || code=$?
    echo "$code" >"$dir/exit"
  ) &
}

failures=0
# expect <case> <exit status> <text in the output> <keys sent, in order>
expect() {
  local dir="$work/$1" sent
  sent="$(tr '\n' ' ' <"$dir/state/keys")"
  if [ "$(cat "$dir/exit")" = "$2" ] && grep -qF -- "$3" "$dir/out" && [ "${sent% }" = "$4" ]; then
    echo "ok: $1"
  else
    failures=$((failures + 1))
    echo "FAIL: $1: want exit $2, '$3' and keys '$4'; got exit $(cat "$dir/exit"), keys '${sent% }' and:"
    sed 's/^/    /' "$dir/out"
  fi
}

# The cases wait on the script's own pauses, so they run side by side.
start j-moves-the-pointer "j Down" "$SHORTCUTS"
start only-down-moves-the-pointer "Down" "$SHORTCUTS"
start no-key-moves-the-pointer "" "$SHORTCUTS"
start ready-by-the-mode-line "j" "$MODE"
start no-entry "Down" "$MODE" --no-entry
start a-tip-is-not-a-ready-prompt "j" 'Tip: change modes (shift+tab to cycle)'
wait

expect j-moves-the-pointer 0 "rendered: Claude Code 2.1.999" "j Enter /workflows Enter"
expect only-down-moves-the-pointer 0 "rendered: Claude Code 2.1.999" "j Down Enter /workflows Enter"
expect no-key-moves-the-pointer 3 "could not move the folder-trust selection" "j Down"
expect ready-by-the-mode-line 0 "rendered: Claude Code 2.1.999" "j Enter /workflows Enter"
expect no-entry 1 "not rendered: Claude Code 2.1.999" "j Down Enter /workflows Enter"
expect a-tip-is-not-a-ready-prompt 3 "the prompt did not become ready" "j Enter"

if [ "$failures" -ne 0 ]; then
  echo "$failures case(s) failed"
  exit 1
fi
echo "all cases passed"
