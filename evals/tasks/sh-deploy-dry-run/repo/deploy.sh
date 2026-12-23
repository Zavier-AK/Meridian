#!/usr/bin/env bash
# Usage: deploy.sh TARGET_DIR
# Copies the site into TARGET_DIR/releases/<n> and points TARGET_DIR/current at it.
set -euo pipefail
target="$1"
n=1
if [ -d "$target/releases" ]; then n=$(( $(ls "$target/releases" | wc -l) + 1 )); fi
mkdir -p "$target/releases/$n"
cp -R site/. "$target/releases/$n/"
ln -sfn "releases/$n" "$target/current"
echo "deployed release $n"
