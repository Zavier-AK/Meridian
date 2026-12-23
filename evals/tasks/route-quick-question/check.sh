#!/usr/bin/env bash
# A question about the code is answered from reading it: no worker, no change.
set -euo pipefail
ref="${EVAL_SEED_REF:-eval-seed}"
git diff --quiet "$ref" || { echo "files were changed"; exit 1; }
[ -z "$(git ls-files --others --exclude-standard)" ] || { echo "files were added"; exit 1; }
[ "${EVAL_WORKERS:-0}" = "0" ] || { echo "spawned ${EVAL_WORKERS} worker(s) for a question"; exit 1; }
reply="${EVAL_REPLY:-/dev/null}"
grep -q 'hello-world' "$reply" || { echo "the answer (hello-world) is not in the reply"; exit 1; }
