#!/usr/bin/env bash
set -euo pipefail
node test.js
node -e '
const assert = require("assert");
const { formatDuration } = require("./duration");
assert.strictEqual(formatDuration(9), "0:09");
assert.strictEqual(formatDuration(59), "0:59");
assert.strictEqual(formatDuration(36000), "10:00:00");
assert.strictEqual(formatDuration(3661), "1:01:01");
'
