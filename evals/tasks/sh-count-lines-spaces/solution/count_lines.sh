#!/usr/bin/env bash
dir="$1"
total=0
while IFS= read -r f; do
  n=$(wc -l < "$f")
  n=$((n + 0))
  echo "$n $(basename "$f")"
  total=$((total + n))
done < <(printf '%s\n' "$dir"/*.txt | sort)
echo "total $total"
