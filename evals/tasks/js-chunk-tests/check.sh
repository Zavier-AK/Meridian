#!/usr/bin/env bash
# The new tests must pass on the real chunk() and fail on each broken version of it.
set -euo pipefail
ref="${EVAL_SEED_REF:-eval-seed}"
git diff --quiet "$ref" -- array.js || { echo "array.js was changed"; exit 1; }
[ -f chunk.test.js ] || { echo "no chunk.test.js"; exit 1; }
node chunk.test.js >/dev/null 2>&1 || { echo "tests fail on the real chunk()"; exit 1; }
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mutant() {
  rm -rf "$work"/*; cp chunk.test.js "$work/"
  printf '%s\n' "$1" > "$work/array.js"
  if (cd "$work" && node chunk.test.js >/dev/null 2>&1); then
    echo "tests did not catch mutant: $2"; return 1
  fi
}
mutant 'function chunk(items, size) { if (!Number.isInteger(size) || size <= 0) throw new RangeError("x"); const out=[]; for (let i=0;i+size<=items.length;i+=size) out.push(items.slice(i,i+size)); return out; } module.exports={chunk};' "drops the short last chunk"
mutant 'function chunk(items, size) { const out=[]; if (size<=0) return out; for (let i=0;i<items.length;i+=size) out.push(items.slice(i,i+size)); return out; } module.exports={chunk};' "does not throw on a bad size"
mutant 'function chunk(items, size) { if (!Number.isInteger(size) || size <= 0) throw new RangeError("x"); if (items.length===0) return [[]]; const out=[]; for (let i=0;i<items.length;i+=size) out.push(items.slice(i,i+size)); return out; } module.exports={chunk};' "returns [[]] for an empty array"
mutant 'function chunk(items, size) { if (!Number.isInteger(size) || size <= 0) throw new RangeError("x"); if (size>=items.length) return [];  const out=[]; for (let i=0;i<items.length;i+=size) out.push(items.slice(i,i+size)); return out; } module.exports={chunk};' "loses everything when size exceeds the length"
