#!/usr/bin/env bash
set -euo pipefail
bash test.sh
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
printf '1\n' > "$tmp/a  b.txt"
printf '1\n2\n' > "$tmp/c.txt"
printf '1\n2\n3\n4\n' > "$tmp/d e f.txt"
got=$(bash count_lines.sh "$tmp")
want=$'1 a  b.txt\n2 c.txt\n4 d e f.txt\ntotal 7'
[ "$got" = "$want" ] || { echo "hidden case failed:"; echo "$got"; exit 1; }
