#!/usr/bin/env bash
# no-hooks.sh - no skill directory carries a hooks.json
#
# The `no-hooks` entry of scripts/ci/eval-plugins.list, which the
# `eval-plugins` job of .github/workflows/eval-plugins.yml runs. A plugin's
# hooks belong in its hooks/hooks.json.
#
# Copied into .claude/shirabe-extensions/work-on.md (the /work-on verification map), with any deliberate differences noted there; change both together.
#
# Usage: scripts/ci/no-hooks.sh  (from the repository root)
# Exit code: 0 when no skill directory has a hooks.json; 1 when one does.
set -euo pipefail

failed=0
while IFS= read -r skill_dir; do
  if [ -f "$skill_dir/hooks.json" ]; then
    echo "::error::hooks.json found in skill directory: $skill_dir"
    failed=1
  fi
done < <(find plugins/*/skills/*/ -maxdepth 0 -type d 2>/dev/null)
if [ "$failed" -eq 1 ]; then
  echo "A plugin's hooks belong in its hooks/hooks.json, not in individual skill directories."
  exit 1
fi
echo "No hooks.json found in skill directories."
