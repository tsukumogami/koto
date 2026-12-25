#!/usr/bin/env bash
# template-compilation.sh - compile every template the koto-skills plugin ships
#
# The `template-compilation` entry of scripts/ci/validate-plugins.list, which
# the `validate-plugins` job of .github/workflows/validate-plugins.yml runs
# after its one release build of koto. Every template is compiled, also after
# one fails, and each failure gets its own error annotation.
#
# Copied into .claude/shirabe-extensions/work-on.md (the /work-on verification map), with any deliberate differences noted there; change both together.
#
# Usage: scripts/ci/template-compilation.sh  (from the repository root, after
# `cargo build --release`; CARGO_TARGET_DIR is honoured)
# Exit code: 0 when every template compiles; 1 when one doesn't, or when there
# is no koto binary to compile with.
set -euo pipefail

# The caller's koto settings win over a scratch HOME and could point koto at
# a real bucket. tests/script_koto_env.rs keeps this before the first koto run.
for name in KOTO_HOME $(compgen -v KOTO_SESSION_); do unset "$name"; done

koto="${CARGO_TARGET_DIR:-target}/release/koto"
if [ ! -x "$koto" ]; then
  echo "::error::no koto binary at $koto; run cargo build --release first"
  exit 1
fi

failed=0
# Find template .md files in koto-templates/ directories, skipping generated artifacts
while IFS= read -r template; do
  case "$template" in *.mermaid.md) continue ;; esac
  echo "--- Compiling: $template"
  if "$koto" template compile "$template"; then
    echo "PASS: $template"
  else
    echo "::error::Template compilation failed: $template"
    failed=1
  fi
done < <(find plugins/koto-skills/skills/ -path '*/koto-templates/*.md' -type f)

if [ "$failed" -eq 1 ]; then
  echo "::error::One or more templates failed compilation"
  exit 1
fi
echo "All templates compiled successfully."
