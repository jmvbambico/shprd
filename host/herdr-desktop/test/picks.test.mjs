// SHP-126 (D24): the three writers of spaces.picked write through a compare with one
// retry, so two panes picking at once lose neither pick.
import test from "node:test";
import assert from "node:assert/strict";

import { PICKED, updatePick, writePick } from "../mods/lib/picks.js";

/** A shared store; `between` runs once, right after the first read of the key. */
function store(initial, between) {
  const data = { [PICKED]: initial };
  let reads = 0;
  return {
    data,
    get: (key) => {
      const value = data[key];
      reads += 1;
      if (reads === 1 && between) between(data);
      return value;
    },
    put: (key, value) => {
      data[key] = value;
    },
  };
}

test("a tidy computed from a stale pick does not overwrite a pick made since", () => {
  const s = store("a", (data) => {
    data[PICKED] = "b"; // another pane picks b after the tidy read a
  });
  // The tidy wants to drop pick "a" for "All spaces" (null), and keeps anything else.
  const wrote = updatePick((now) => (now === "a" ? null : undefined), s.put, s.get);
  assert.equal(wrote, undefined);
  assert.equal(s.data[PICKED], "b");
});

test("two panes picking at once both land: the later one wins, neither is torn", () => {
  const s = store(null);
  writePick("a", s.put, s.get);
  writePick("b", s.put, s.get);
  assert.equal(s.data[PICKED], "b");
});

test("a pick that moved during the write is retried once on the new value", () => {
  const seen = [];
  const s = store("a", (data) => {
    data[PICKED] = "b";
  });
  const wrote = updatePick((now) => {
    seen.push(now);
    return `${now}+`;
  }, s.put, s.get);
  assert.deepEqual(seen, ["a", "b"]);
  assert.equal(wrote, "b+");
  assert.equal(s.data[PICKED], "b+");
});
