#!/usr/bin/env bash
# decider-dependency-tree.sh - keep async HTTP stacks out of the build
#
# The first half of the `decider-checks` entry of
# scripts/ci/static-checks.list. The decider must not pull an async HTTP
# stack or a second attohttpc into the build.
#
# Usage: scripts/ci/decider-dependency-tree.sh  (from the repository root)
# Exit code: 0 when the tree is clean; 1 when it lists tokio, hyper, reqwest
# or ureq, or more than one attohttpc.
set -euo pipefail
banned="$(cargo tree --workspace -e normal,build,dev --prefix none \
  | awk '{print $1}' | grep -E '^(tokio|hyper|reqwest|ureq)(-.*)?$' | sort -u || true)"
if [ -n "$banned" ]; then
  # shellcheck disable=SC2086,SC2116 # joins the names on one line
  echo "::error::cargo tree lists an async HTTP stack: $(echo $banned)"
  exit 1
fi
atto="$(cargo tree --workspace -d -e normal,build,dev --depth 0 --prefix none \
  | grep -cE '^attohttpc v' || true)"
if [ "$atto" -gt 1 ]; then
  echo "::error::cargo tree -d lists more than one attohttpc"
  cargo tree --workspace -d -i attohttpc || true
  exit 1
fi
echo "PASS: no tokio, hyper, reqwest, or ureq; one attohttpc"
