const assert = require("assert");
const { formatDuration } = require("./duration");

assert.strictEqual(formatDuration(0), "0:00");
assert.strictEqual(formatDuration(65), "1:05");
assert.strictEqual(formatDuration(600), "10:00");
assert.strictEqual(formatDuration(3600), "1:00:00");
assert.strictEqual(formatDuration(3725), "1:02:05");
console.log("ok");
