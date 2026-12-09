import { test } from "node:test";
import assert from "node:assert/strict";
import { FocusPool } from "../mods/lib/focuspool.js";

test("ensure grows, never shrinks, and makes handles only when asked", () => {
  let made = 0;
  const pool = new FocusPool(() => ({ n: ++made }), 2);
  assert.equal(made, 0);
  assert.equal(pool.get(0), null);
  pool.ensure(3);
  assert.equal(pool.size, 3);
  assert.equal(made, 6);
  pool.ensure(1);
  assert.equal(pool.size, 3);
  assert.notEqual(pool.get(2, 1), null);
  assert.equal(pool.get(3, 0), null);
});

test("sync covers every held row with no cap", () => {
  const pool = new FocusPool(() => ({}), 1);
  pool.sync(5, 2);
  assert.equal(pool.size, 5);
  pool.sync(5, 40);
  assert.equal(pool.size, 40);
  pool.sync(5, 1500);
  assert.equal(pool.size, 1500);
  assert.notEqual(pool.get(1499, 0), null);
});
