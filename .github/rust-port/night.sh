#!/usr/bin/env bash
# One long run for a port branch: every step writes its log to $OUT and none stops the others.
# $OUT/steps.tsv holds "step<TAB>exit code<TAB>seconds" for the summary.
set -uo pipefail
group="${GITHUB_REF_NAME#rust/}"
root="$PWD"
engine="$root/engine/target/release/hoi4-engine"
# An engine that grows past 12 GB is stopped before the machine is.
export HOI4_PARITY_ENGINE_MAX_MB=12000
export CARGO_TERM_COLOR=never NO_COLOR=1 FORCE_COLOR=0
mkdir -p "$OUT"
: > "$OUT/steps.tsv"

step() { # name, minutes, command
  local name="$1" minutes="$2" started=$SECONDS code
  echo "::group::$name"
  timeout --kill-after=30 "${minutes}m" bash -c "set -o pipefail; $3" > "$OUT/$name.txt" 2>&1
  code=$?
  printf '%s\t%s\t%s\n' "$name" "$code" "$((SECONDS - started))" >> "$OUT/steps.tsv"
  tail -n 40 "$OUT/$name.txt"
  echo "::endgroup::"
  echo "$name: exit $code after $((SECONDS - started)) s"
}

# The tools of the group, for the benchmark cases. Tools that no branch has moved yet are not
# measured on the large mod: both sides would run the same TypeScript.
case "$group" in
  health) tools='script_validate mod_health script_guard error_log explain_error' ;;
  compat-assets) tools='compat_check tech_inspect' ;;
  events-localisation) tools='event_inspect decision_inspect localisation_inspect' ;;
  writers) tools='idea_write character_write country_write event_write decision_write tech_write doctrine_write common_write localisation_write' ;;
  server) tools='skill reference_search script_guard source_lookup mod_index explain_error system_inspect' ;;
  probability-jobs) tools='probability_analyze probability_inspect job_inspect job_cancel' ;;
  reference-tests) tools='reference_search reference_read reference_context source_lookup mod_index skill localisation_inspect idea_inspect system_inspect unit_inspect asset_inspect impact_inspect mechanic_test scenario_test package_check' ;;
  focus) tools='focus_inspect focus_rewrite' ;;
  gui) tools='gui_inspect' ;;
  map) tools='map_inspect map_rewrite' ;;
  *) tools='' ;;
esac
list="$(for tool in $tools; do printf 'hoi4.%s,' "$tool"; done)"
list="${list%,}"

step format 5 'cd engine && cargo fmt --all -- --check -l'
(cd engine && cargo fmt --all) || true
# The benchmark needs the shipped profile, so the build uses it. Warnings do not stop it.
step build 40 'cd engine && cargo build --release -p hoi4-engine-cli --features test-abort'
step clippy 40 'cd engine && cargo clippy --release --all-targets --keep-going -- -D warnings'
export CARGO_PROFILE_DEV_OPT_LEVEL=1 CARGO_PROFILE_DEV_DEBUG=0
crates="$(bash .github/rust-port/changed-crates.sh)"
step rust-tests 60 "cd engine && cargo test --no-fail-fast $crates"
# What a machine can repair by itself: lints with a safe suggestion, format, the lock file.
step repairs 30 'cd engine && cargo clippy --release --fix --allow-dirty --allow-staged --all-targets --keep-going; cargo fmt --all; true'
git diff -- engine > "$OUT/repairs.patch"
git checkout -q -- engine

step packages 15 'npm ci'
step types 10 'npm run typecheck'
changed="$(git diff --name-only --diff-filter=d origin/main...HEAD -- '*.ts' | tr '\n' ' ')"
step lint 15 "node --max-old-space-size=6144 node_modules/eslint/bin/eslint.js --no-warn-ignored $changed"

if test -x "$engine"; then
  export HOI4_ENGINE="$engine"
  parity="$(bash .github/rust-port/group-tests.sh "$GITHUB_REF_NAME" | grep -i parity | tr '\n' ' ')"
  if test -n "$parity"; then step parity 60 "npx vitest run --reporter=verbose $parity"; fi
  others="$(bash .github/rust-port/group-tests.sh "$GITHUB_REF_NAME" | grep -vi parity | tr '\n' ' ')"
  if test -n "$others"; then step tool-tests 75 "npx vitest run --reporter=dot $others"; fi

  # The released side: main with an engine of its own.
  step main-build 45 '
    git worktree add --detach .tmp/main origin/main &&
    cd .tmp/main && npm ci && npm run build &&
    cd engine && CARGO_TARGET_DIR="$PWD/target" cargo build --release -p hoi4-engine-cli --features test-abort'
  step branch-build 10 'npm run build'
  reference="$root/.tmp/main/engine/target/release/hoi4-engine"
  if test -x "$reference" && test -f dist/bin/stdio.js && test -f .tmp/main/dist/bin/stdio.js; then
    # The parity script of this group takes two built checkouts instead of a test file.
    if test -f scripts/compat-assets-parity.ts && test "$group" = compat-assets; then
      step parity-script 60 "npx tsx scripts/compat-assets-parity.ts --reference .tmp/main --reference-engine '$reference' --candidate-engine '$engine'"
    fi
    servers="--reference 'HOI4_ENGINE=$reference node $root/.tmp/main/dist/bin/stdio.js' --candidate 'HOI4_PORT_PARITY=off HOI4_ENGINE=$engine node $root/dist/bin/stdio.js' --reference-label main --candidate-label branch"
    if test -n "$list"; then
      step compare-small 40 "npx tsx scripts/bench/cli.ts --compare --dump --runs 3 --repeat 5 --tool $list --out '$OUT/small' $servers"
      if test "$group" != gui && test "$group" != map; then
        step compare-large 150 "npx tsx scripts/bench/cli.ts --compare --dump --filler 40000 --runs 1 --repeat 1 --call-timeout 600 --tool $list --out '$OUT/large' $servers"
      fi
    fi
  fi
fi
exit 0
