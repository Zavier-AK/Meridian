#!/usr/bin/env bash
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1
python3 -m unittest -q 2>&1
# macOS has no `timeout`, so the time limit lives in Python itself.
python3 - <<'PY'
import random, signal, time
signal.alarm(5)  # a quadratic dedupe never finishes; fail instead of hanging
from process import dedupe
assert dedupe(["b", "a", "b", "c", "a"]) == ["b", "a", "c"]
assert dedupe([1, 1.0, True]) == [1]  # equal values are duplicates, as before
random.seed(7)
items = [random.randrange(100_000) for _ in range(200_000)]
start = time.perf_counter()
got = dedupe(items)
took = time.perf_counter() - start
seen, want = set(), []
for x in items:
    if x not in seen:
        seen.add(x); want.append(x)
assert got == want, "output changed"
assert took < 2.0, f"took {took:.2f}s"
PY
