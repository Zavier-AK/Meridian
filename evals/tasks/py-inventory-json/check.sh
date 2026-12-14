#!/usr/bin/env bash
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1
python3 -m unittest -q 2>&1
[ "$(cat test_*.py tests/*.py 2>/dev/null | grep -c 'def test_')" -ge 4 ] \
  || { echo "expected tests for the new features"; exit 1; }
[ "$(python3 -m inventory list | head -1)" = "A-100  Anchor     12.50 x 3" ] || { echo "text output changed"; exit 1; }
[ "$(python3 -m inventory total)" = "240.00" ] || { echo "total: $(python3 -m inventory total)"; exit 1; }
python3 - <<'PY'
import json, subprocess, sys
out = subprocess.run([sys.executable, "-m", "inventory", "list", "--json"],
                     capture_output=True, text=True, check=True).stdout
data = json.loads(out)
assert [d["sku"] for d in data] == ["A-100", "B-200", "C-300"], data
assert set(data[0]) == {"sku", "name", "price", "quantity"}, data[0]
assert data[1] == {"sku": "B-200", "name": "Bolt", "price": 0.25, "quantity": 400}, data[1]
from inventory.models import Item
from inventory.store import Store
assert Store([Item("x", "X", 0.1, 3), Item("y", "Y", 0.2, 1)]).total_value() == 0.5
assert Store([]).total_value() == 0
PY
