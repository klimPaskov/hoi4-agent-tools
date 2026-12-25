#!/usr/bin/env bash
# Cargo rebuilds a crate when a source file is newer than its last build, and a checkout makes
# every file new. "save" records the content of every engine file beside the build. "restore" ages
# all of them and touches only the files whose content changed since, so unchanged crates stay built.
set -euo pipefail
record=engine/target/sources.txt
current() { git ls-tree -r HEAD engine | awk '{print $3 "\t" $4}' FS='[ \t]' | sort; }
case "$1" in
  save) mkdir -p engine/target && current > "$record" ;;
  restore)
    test -f "$record" || exit 0
    git ls-files -z engine | xargs -0 touch -d '2001-01-01'
    current | comm -23 - "$record" | cut -f2- | tr '\n' '\0' | xargs -0 -r touch
    # A removed file leaves no trace in the working tree: rebuild its crate through its manifest.
    comm -13 <(current | cut -f2- | sort) <(cut -f2- "$record" | sort) | while read -r gone; do
      crate="$(echo "$gone" | cut -d/ -f1-3)"
      if test -f "$crate/Cargo.toml"; then touch "$crate/Cargo.toml"; fi
    done
    ;;
esac
