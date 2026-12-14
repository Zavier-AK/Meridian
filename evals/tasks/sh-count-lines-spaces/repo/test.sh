#!/usr/bin/env bash
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
printf 'a\nb\n' > "$tmp/plain.txt"
printf 'x\ny\nz\n' > "$tmp/with space.txt"
got=$(bash "$(dirname "$0")/count_lines.sh" "$tmp")
want=$'2 plain.txt\n3 with space.txt\ntotal 5'
if [ "$got" != "$want" ]; then
  echo "FAIL"; echo "got:"; echo "$got"; echo "want:"; echo "$want"; exit 1
fi
echo ok
