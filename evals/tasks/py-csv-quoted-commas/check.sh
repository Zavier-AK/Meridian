#!/usr/bin/env bash
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1
python3 -m unittest -q 2>&1
[ "$(cat test_*.py tests/*.py 2>/dev/null | grep -c 'def test_')" -ge 3 ] || { echo "no regression test"; exit 1; }
python3 - <<'PY'
import csv, io, subprocess, sys, tempfile, os
out = subprocess.run([sys.executable, "export.py", "customers.csv"], capture_output=True, text=True, check=True).stdout
rows = list(csv.reader(io.StringIO(out)))
assert rows[0] == ["id", "name", "city"], rows[0]
assert rows[2] == ["2", "Smith, Jane", "LEEDS"], rows[2]
assert all(len(r) == 3 for r in rows), rows
with tempfile.NamedTemporaryFile("w", suffix=".csv", delete=False, newline="") as f:
    f.write('id,name,city\n9,"Quote ""Q"" Person","Paris, TX"\n')
out = subprocess.run([sys.executable, "export.py", f.name], capture_output=True, text=True, check=True).stdout
os.unlink(f.name)
rows = list(csv.reader(io.StringIO(out)))
assert rows[1] == ["9", 'Quote "Q" Person', "PARIS, TX"], rows[1]
PY
