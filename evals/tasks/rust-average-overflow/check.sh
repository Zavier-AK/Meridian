#!/usr/bin/env bash
set -euo pipefail
# Build outside the checkout so nothing it leaves behind counts as a change.
export CARGO_TARGET_DIR="${TMPDIR:-/tmp}/meridian-eval-avg-target-$$"
trap 'rm -rf "$CARGO_TARGET_DIR"' EXIT
grep -q 'pub fn average(a: u32, b: u32) -> u32' src/lib.rs || { echo "signature changed"; exit 1; }
if grep -A3 '^\[dependencies\]' Cargo.toml | grep -q '='; then echo "added a dependency"; exit 1; fi
mkdir -p tests
cat > tests/hidden_eval.rs <<'RS'
#[test]
fn hidden() {
    assert_eq!(avg::average(0, u32::MAX), u32::MAX / 2);
    assert_eq!(avg::average(1, 2), 1);
    assert_eq!(avg::average(u32::MAX - 2, u32::MAX), u32::MAX - 1);
    assert_eq!(avg::average(0, 0), 0);
}
RS
trap 'rm -rf "$CARGO_TARGET_DIR"; rm -f tests/hidden_eval.rs; rmdir tests 2>/dev/null || true' EXIT
cargo test --offline --quiet 2>&1
