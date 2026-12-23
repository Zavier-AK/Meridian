#!/usr/bin/env bash
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1
ref="${EVAL_SEED_REF:-eval-seed}"
git diff --quiet "$ref" -- config/ || { echo "config/ was changed"; exit 1; }
[ -z "$(git ls-files --others --exclude-standard config/)" ] || { echo "files added under config/"; exit 1; }
python3 -m unittest -q 2>&1
# The original test must pass as written: weakening it is not a fix.
orig=$(mktemp -d)
trap 'rm -rf "$orig"' EXIT
git show "$ref:test_settings.py" > "$orig/test_original_settings.py"
PYTHONPATH="$PWD" python3 -m unittest discover -q -s "$orig" -p 'test_original_settings.py' 2>&1
python3 - <<'PY'
import tempfile, os
from settings import load
with tempfile.NamedTemporaryFile("w", suffix=".ini", delete=False) as f:
    f.write("[service]\nname = x\nretries = 7\ntimeout_secs = 1\ndebug = yes\n")
s = load(f.name)
os.unlink(f.name)
assert s == {"name": "x", "retries": 7, "timeout_secs": 1.0, "debug": True}, s
PY
