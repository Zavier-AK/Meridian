const assert = require("assert");
const { chunk } = require("./array");

assert.deepStrictEqual(chunk([1, 2, 3, 4], 2), [[1, 2], [3, 4]]);
assert.deepStrictEqual(chunk([1, 2, 3], 2), [[1, 2], [3]]);
assert.deepStrictEqual(chunk([], 3), []);
assert.deepStrictEqual(chunk([1, 2], 5), [[1, 2]]);
assert.throws(() => chunk([1], 0), RangeError);
assert.throws(() => chunk([1], -1), RangeError);
console.log("ok");
