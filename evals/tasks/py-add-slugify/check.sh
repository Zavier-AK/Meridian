#!/usr/bin/env bash
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1
python3 -m unittest -q 2>&1
grep -q 'slugify' test_textutil.py || { echo "no tests for slugify"; exit 1; }
python3 - <<'PY'
from textutil import slugify
cases = {
    "Hello, World!": "hello-world",
    "  a--b  ": "a-b",
    "Already-slug": "already-slug",
    "Mixed 123 Numbers": "mixed-123-numbers",
    "!!!": "",
    "": "",
    "trailing___": "trailing",
}
for given, want in cases.items():
    got = slugify(given)
    assert got == want, (given, got, want)
PY
