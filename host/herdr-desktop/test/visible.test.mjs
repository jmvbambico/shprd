// SHP-214: polling pauses while the window is hidden and catches up when it shows.

import test from "node:test";
import assert from "node:assert/strict";

import * as herdr from "herdr";
import { BoardReader } from "../mods/lib/feed.js";
import { everyVisible, windowVisible } from "../mods/lib/visible.js";

test.beforeEach(() => {
  herdr.reset();
  herdr.setWindowVisible(true);
});

/** A `cx` whose `timer.every` callbacks the test fires by hand. */
function fakeCx() {
  const timers = [];
  return {
    timers,
    timer: { every: (ms, fn) => (timers.push({ ms, fn }), { cancel() {} }), after: () => ({ cancel() {} }) },
    notify() {},
    sleep: () => Promise.resolve(),
    tick() {
      for (const t of timers) t.fn(this);
    },
  };
}

test("windowVisible reads window()?.visible and treats no window as visible", () => {
  assert.equal(windowVisible(), true);
  herdr.setWindowVisible(false);
  assert.equal(windowVisible(), false);
  assert.equal(windowVisible(() => null), true);
});

test("everyVisible makes no call while hidden and one at once when shown", () => {
  const cx = fakeCx();
  let clock = 0;
  let calls = 0;
  everyVisible(cx, 5000, () => calls++, { now: () => clock });
  herdr.setWindowVisible(false);
  for (let i = 0; i < 100; i++) {
    clock += 5000;
    cx.tick();
  }
  assert.equal(calls, 0);
  herdr.setWindowVisible(true);
  clock += 1;
  cx.tick();
  assert.equal(calls, 1);
  cx.tick();
  assert.equal(calls, 1, "not again before the period");
  clock += 5000;
  cx.tick();
  assert.equal(calls, 2);
});

test("the board reader makes no request while hidden and one right after it shows", async () => {
  const cx = fakeCx();
  let reads = 0;
  const reader = new BoardReader();
  reader.read = () => {
    reads++;
    return Promise.resolve();
  };
  reader.start(cx);
  assert.equal(reads, 1, "start reads once");
  herdr.setWindowVisible(false);
  const before = reads;
  await new Promise((r) => setTimeout(r, 5));
  for (let i = 0; i < 20; i++) cx.tick();
  assert.equal(reads, before, "no request while hidden");
  herdr.setWindowVisible(true);
  cx.tick();
  assert.equal(reads, before + 1, "one request right after it shows");
});
