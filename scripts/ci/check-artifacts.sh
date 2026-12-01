#!/usr/bin/env bash
# check-artifacts.sh - fail when wip/ still holds intermediate work artifacts
#
# The `check-artifacts` entry of scripts/ci/static-checks.list. It is
# `ready-only`: a draft pull request may carry wip/, a ready one may not.
#
# Usage: scripts/ci/check-artifacts.sh  (from the repository root)
# Exit code: 0 when wip/ is absent or empty; 1 when it holds anything.
dir=wip
if [ -d "$dir" ] && [ "$(ls -A "$dir" 2>/dev/null)" ]; then
  echo "::error::$dir/ contains intermediate work artifacts that should not be merged into main. Delete this folder before merging, or convert the PR to a draft while work is in progress."
  ls -la "$dir/"
  exit 1
fi
exit 0
