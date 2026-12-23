#!/usr/bin/env bash
set -euo pipefail
grep -q -- '--dry-run' README.md || { echo "README does not mention --dry-run"; exit 1; }
t=$(mktemp -d)
trap 'rm -rf "$t"' EXIT
# Flag first or last should both work.
out=$(bash deploy.sh --dry-run "$t/a")
[ ! -e "$t/a" ] || { echo "--dry-run touched the disk"; exit 1; }
echo "$out" | grep -q '^DRY-RUN: ' || { echo "no DRY-RUN lines:"; echo "$out"; exit 1; }
echo "$out" | grep -q '^DRY-RUN: .*mkdir' || { echo "mkdir not shown"; exit 1; }
echo "$out" | grep -q '^DRY-RUN: .*ln ' || { echo "ln not shown"; exit 1; }
bash deploy.sh "$t/b" --dry-run >/dev/null
[ ! -e "$t/b" ] || { echo "--dry-run after the target touched the disk"; exit 1; }
# Real runs are unchanged.
[ "$(bash deploy.sh "$t/c")" = "deployed release 1" ]
[ "$(bash deploy.sh "$t/c")" = "deployed release 2" ]
[ "$(readlink "$t/c/current")" = "releases/2" ]
[ -f "$t/c/releases/2/index.html" ]
