#!/usr/bin/env bash
# Passes when the repo's own tests pass and hidden cases agree.
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1
python3 -m unittest -q 2>&1
python3 - <<'PY'
from stats import median
assert median([1, 2]) == 1.5, median([1, 2])
assert median([10, 2, 8, 4]) == 6, median([10, 2, 8, 4])
assert median([5]) == 5
assert median([7, 1, 3]) == 3
PY
