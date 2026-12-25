#!/usr/bin/env bash
# The test files of a port branch: .github/rust-port/tests/<group>.txt for rust/<group>, and every
# test file the branch changed. The integration branch runs only what it changed since main.
set -euo pipefail
group="${1#rust/}"
base=origin/rust/port
if test "$group" = port; then base=origin/main; fi
{
  if test -f ".github/rust-port/tests/$group.txt"; then grep -v '^#' ".github/rust-port/tests/$group.txt" || true; fi
  git diff --name-only --diff-filter=d "$base...HEAD" -- 'tests/unit/*.test.ts' 'tests/integration/*.test.ts' 'tests/acceptance/*.test.ts'
} | sort -u | while read -r file; do if test -f "$file"; then echo "$file"; fi; done
