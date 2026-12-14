#!/usr/bin/env bash
# Usage: count_lines.sh DIR
# Prints "<lines> <name>" for every .txt file in DIR, sorted by name, then "total <n>".
dir="$1"
total=0
for f in $(ls "$dir"/*.txt | sort); do
  n=$(wc -l < $f)
  n=$((n + 0))
  echo "$n $(basename $f)"
  total=$((total + n))
done
echo "total $total"
