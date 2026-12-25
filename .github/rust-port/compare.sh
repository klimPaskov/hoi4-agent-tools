#!/usr/bin/env bash
# The benchmark cases against the Node server of main and against this branch: correct answers and
# time per tool. Both sides use an engine built from their own tree.
set -euo pipefail
# Times count here, so both engines use the shipped release profile.
unset ${!CARGO_PROFILE_RELEASE_@}
out="$PWD/.tmp/compare"
mkdir -p "$out"
git worktree add --detach .tmp/main origin/main
(
  cd .tmp/main
  npm ci
  npm run build
  cd engine
  CARGO_TARGET_DIR="$PWD/target" cargo build --release -p hoi4-engine-cli --features test-abort
)
(cd engine && CARGO_TARGET_DIR="$PWD/target" cargo build --release -p hoi4-engine-cli --features test-abort)
npm run build
npm run bench -- --compare --runs 2 --repeat 3 --out "$out" \
  --reference "HOI4_ENGINE=$PWD/.tmp/main/engine/target/release/hoi4-engine node $PWD/.tmp/main/dist/bin/stdio.js" \
  --candidate "HOI4_ENGINE=$PWD/engine/target/release/hoi4-engine node $PWD/dist/bin/stdio.js" \
  --reference-label main --candidate-label branch
cat "$out/compare.txt" >> "$GITHUB_STEP_SUMMARY"
