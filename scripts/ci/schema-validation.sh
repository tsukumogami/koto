#!/usr/bin/env bash
# schema-validation.sh - check plugin.json and marketplace.json have their required fields
#
# The `schema-validation` entry of scripts/ci/validate-plugins.list, which the
# `validate-plugins` job of .github/workflows/validate-plugins.yml runs. It
# needs jq and no build.
#
# Copied into .claude/shirabe-extensions/work-on.md (the /work-on verification map), with any deliberate differences noted there; change both together.
#
# Usage: scripts/ci/schema-validation.sh  (from the repository root)
# Exit code: 0 when both files have every required field; 1 at the first
# missing file or field.
set -euo pipefail

PLUGIN_JSON="plugins/koto-skills/.claude-plugin/plugin.json"
echo "--- Validating: $PLUGIN_JSON"

# Check file exists
test -f "$PLUGIN_JSON" || { echo "::error::$PLUGIN_JSON not found"; exit 1; }

# Check required fields are present and non-empty
jq -e '.name and (.name | length > 0)' "$PLUGIN_JSON" > /dev/null || {
  echo "::error::plugin.json: 'name' field is missing or empty"; exit 1;
}
jq -e '.version and (.version | length > 0)' "$PLUGIN_JSON" > /dev/null || {
  echo "::error::plugin.json: 'version' field is missing or empty"; exit 1;
}
jq -e '.skills and (.skills | length > 0)' "$PLUGIN_JSON" > /dev/null || {
  echo "::error::plugin.json: 'skills' field is missing or empty"; exit 1;
}
echo "PASS: plugin.json has required fields (name, version, skills)"

MARKETPLACE_JSON=".claude-plugin/marketplace.json"
echo "--- Validating: $MARKETPLACE_JSON"

# Check file exists
test -f "$MARKETPLACE_JSON" || { echo "::error::$MARKETPLACE_JSON not found"; exit 1; }

# Check required fields are present and non-empty
jq -e '.name and (.name | length > 0)' "$MARKETPLACE_JSON" > /dev/null || {
  echo "::error::marketplace.json: 'name' field is missing or empty"; exit 1;
}
jq -e '.owner and (.owner | length > 0)' "$MARKETPLACE_JSON" > /dev/null || {
  echo "::error::marketplace.json: 'owner' field is missing or empty"; exit 1;
}
jq -e '.plugins and (.plugins | length > 0)' "$MARKETPLACE_JSON" > /dev/null || {
  echo "::error::marketplace.json: 'plugins' field is missing or empty"; exit 1;
}
echo "PASS: marketplace.json has required fields (name, owner, plugins)"
