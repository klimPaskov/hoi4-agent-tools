#!/usr/bin/env bash
# "-p <package>" for every engine crate that differs from the integration branch, or from main on
# the integration branch itself.
set -euo pipefail
base=origin/rust/port
if test "${GITHUB_REF_NAME:-}" = rust/port; then base=origin/main; fi
git diff --name-only "$base...HEAD" -- engine/crates | cut -d/ -f3 | sort -u | while read -r crate; do
  if test -f "engine/crates/$crate/Cargo.toml"; then
    sed -n 's/^name = "\(hoi4-.*\)"$/-p \1/p' "engine/crates/$crate/Cargo.toml" | head -1
  fi
done | tr '\n' ' '
