#!/usr/bin/env bash
# Usage: deploy.sh [--dry-run] TARGET_DIR
set -euo pipefail
dry=0
args=()
for a in "$@"; do
  if [ "$a" = "--dry-run" ]; then dry=1; else args+=("$a"); fi
done
target="${args[0]}"
run() { if [ "$dry" = 1 ]; then echo "DRY-RUN: $*"; else "$@"; fi; }
n=1
if [ -d "$target/releases" ]; then n=$(( $(ls "$target/releases" | wc -l) + 1 )); fi
run mkdir -p "$target/releases/$n"
run cp -R site/. "$target/releases/$n/"
run ln -sfn "releases/$n" "$target/current"
[ "$dry" = 1 ] || echo "deployed release $n"
