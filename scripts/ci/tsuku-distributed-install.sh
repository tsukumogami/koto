#!/usr/bin/env bash
# tsuku-distributed-install.sh - check koto's tsuku recipe, or install from it
#
# The `tsuku-distributed-install` entry of scripts/ci/static-checks.list,
# which is last in that list: on a push it puts a released koto on PATH.
#
# On a pull request (SUITE_EVENT=pr) it validates the recipe in the tree and
# fails closed. It checks that tsuku is on PATH and that the recipe exists,
# then runs `tsuku validate` on a file that isn't TOML, outside the work tree,
# to prove the validator rejects junk; a validator that accepts it fails the
# entry. Last it runs `tsuku validate --strict` on the recipe. Every failure
# names .tsuku-recipes/koto.toml, and nothing turns one into a pass. With
# SUITE_EVENT unset, which is a local run of the list, it does what a pull
# request does: only CI's push event installs anything.
#
# On a push to main (SUITE_EVENT=push) it installs koto through the
# distributed recipe and runs the installed binary.
#
# Usage: [SUITE_EVENT=<pr|push>] scripts/ci/tsuku-distributed-install.sh
#   (from the repository root, with tsuku on PATH)
# Exit code: 0 done; 1 the recipe check failed, or the install or the
# installed koto failed; 2 any other event.
set -euo pipefail

# The caller's koto settings win over a scratch HOME and could point koto at
# a real bucket. tests/script_koto_env.rs keeps this before the first koto run.
for name in KOTO_HOME $(compgen -v KOTO_SESSION_); do unset "$name"; done

export TSUKU_TELEMETRY=0

RECIPE=.tsuku-recipes/koto.toml

fail() {
  echo "::error file=$RECIPE::$1" >&2
  exit 1
}

# Run tsuku with the runner's workflow commands paused, so recipe text tsuku
# quotes in its output can't be read as an annotation or a mask.
run_tsuku() {
  local token rc
  token="tsuku-$RANDOM$RANDOM$RANDOM"
  echo "::stop-commands::$token"
  if tsuku "$@"; then rc=0; else rc=$?; fi
  echo "::$token::"
  return "$rc"
}

check_recipe() {
  if ! command -v tsuku >/dev/null 2>&1; then
    fail "tsuku is not on PATH; $RECIPE was not checked"
  fi
  if [ ! -f "$RECIPE" ]; then
    fail "recipe file $RECIPE is missing"
  fi

  local junk_dir
  junk_dir=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/koto-recipe-selfcheck.XXXXXX")
  # shellcheck disable=SC2064 # expand junk_dir now: it is local to this function
  trap "rm -rf '$junk_dir'" EXIT
  printf 'this is not a recipe [[[\n' >"$junk_dir/not-a-recipe.toml"

  if run_tsuku validate "$junk_dir/not-a-recipe.toml"; then
    fail "validator accepted a non-recipe; $RECIPE was not checked"
  fi

  if ! run_tsuku validate --strict "$RECIPE"; then
    fail "recipe validation failed for $RECIPE"
  fi
  echo "tsuku-distributed-install: $RECIPE is valid"
}

case "${SUITE_EVENT:-pr}" in
  pr)
    check_recipe
    ;;
  push)
    tsuku install tsukumogami/koto -y
    koto version
    ;;
  *)
    echo "tsuku-distributed-install: SUITE_EVENT is '$SUITE_EVENT'; expected pr or push" >&2
    exit 2
    ;;
esac
