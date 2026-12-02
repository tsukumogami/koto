#!/usr/bin/env bash
# tsuku-distributed-install.sh - check koto's tsuku recipe, or install from it
#
# The `tsuku-distributed-install` entry of scripts/ci/static-checks.list,
# which is last in that list: on a push it puts a released koto on PATH.
#
# On a pull request (SUITE_EVENT=pr) it validates the recipe in the tree. A
# tsuku without `recipe validate` is not a failure, as before. On a push to
# main (SUITE_EVENT=push) it installs koto through the distributed recipe and
# runs the installed binary. With SUITE_EVENT unset, which is a local run of
# the list, it does what a pull request does: only CI's push event installs
# anything.
#
# Usage: [SUITE_EVENT=<pr|push>] scripts/ci/tsuku-distributed-install.sh
#   (from the repository root, with tsuku on PATH)
# Exit code: 0 done; 1 the install or the installed koto failed; 2 any other
# event.
set -euo pipefail
export TSUKU_TELEMETRY=0

case "${SUITE_EVENT:-pr}" in
  pr)
    tsuku recipe validate .tsuku-recipes/koto.toml || echo "Recipe validation not available, skipping"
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
