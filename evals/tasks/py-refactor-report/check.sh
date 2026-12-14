#!/usr/bin/env bash
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1
want='SALES
north      1200   14
south       950    9
east       3100   31

RETURNS
north        40    1
east        310    5

TARGETS
north      1500   15
south       900   10
east       3000   30'
got=$(python3 report.py)
[ "$got" = "$want" ] || { echo "output changed:"; diff <(echo "$want") <(echo "$got") || true; exit 1; }
grep -q 'def _format_row' report.py || { echo "no _format_row helper"; exit 1; }
n=$(grep -c 'ljust(8)' report.py || true)
[ "$n" -le 1 ] || { echo "formatting still duplicated ($n copies)"; exit 1; }
python3 -c 'import report; print(report._format_row("x", 1, 2))' >/dev/null
