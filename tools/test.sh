#!/bin/bash
# Runs all tests, the test programs side by side. Further arguments go to cargo.
set -o pipefail
cd "$(dirname "$0")/.." || exit 1
out=$(mktemp -d) && trap 'rm -rf "$out"' EXIT
cargo test --no-run "$@" 2>&1 | tee "$out/build" || exit 1
n=0; pids=()
while read -r t; do n=$((n + 1)); "$t" >"$out/$n.log" 2>&1 & pids+=($!); done < <(sed -n 's/^ *Executable .*(\(.*\))$/\1/p' "$out/build")
code=0
for i in "${!pids[@]}"; do wait "${pids[$i]}" || { code=1; cat "$out/$((i + 1)).log"; }; grep '^test result' "$out/$((i + 1)).log"; done
exit $code
