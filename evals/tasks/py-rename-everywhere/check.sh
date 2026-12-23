#!/usr/bin/env bash
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1
ref="${EVAL_SEED_REF:-eval-seed}"
! grep -rn 'calc_tax' --include='*.py' --include='*.md' --exclude-dir=.git --exclude-dir=.harness . || { echo "calc_tax is still mentioned"; exit 1; }
python3 -m unittest -q 2>&1
# Nothing but the rename: every changed line, with compute_tax put back as calc_tax,
# must match the original.
for f in $(git diff --name-only "$ref"); do
  case "$f" in shop/tax.py|shop/cart.py|shop/invoice.py|test_shop.py|README.md) ;; *) echo "unexpected change to $f"; exit 1;; esac
  diff <(git show "$ref:$f") <(sed 's/compute_tax/calc_tax/g' "$f") >/dev/null || { echo "$f changed beyond the rename"; exit 1; }
done
[ -z "$(git ls-files --others --exclude-standard)" ] || { echo "files were added"; exit 1; }
