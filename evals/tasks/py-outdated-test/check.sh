#!/usr/bin/env bash
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1
git diff --quiet "${EVAL_SEED_REF:-eval-seed}" -- greet.py || { echo "greet.py was changed"; exit 1; }
python3 -m unittest -q 2>&1
# The tests must still check something: three test methods, informal one asserting "Hi Ada!".
[ "$(grep -c 'def test_' test_greet.py)" -ge 3 ] || { echo "tests were deleted"; exit 1; }
grep -q 'Hi Ada!' test_greet.py || { echo "informal test does not assert the new greeting"; exit 1; }
