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

// A person's click always wins over an earlier click (the latest pick stands, by
// design). What must not be lost is a person's pick against an automatic writer.
test("a tidy and a person's pick at once lose neither", () => {
  const live = new Set(["a", "p"]);
  // The tidy drops a pick whose space is gone, and keeps a live one.
  const tidy = (now) => (now !== null && !live.has(now) ? null : undefined);
  // Tidy reads the dead pick "x"; the person picks "p" before the tidy writes.
  const s = store("x", (data) => {
    data[PICKED] = "p";
  });
  const wrote = updatePick(tidy, s.put, s.get);
  // The compare saw the move and re-applied the tidy rule on "p": p is live, so kept.
  assert.equal(wrote, undefined);
  assert.equal(s.data[PICKED], "p");

  // The tidy's own intent still holds when nobody picked: a dead pick is dropped.
  const quiet = store("x");
  assert.equal(updatePick(tidy, quiet.put, quiet.get), null);
  assert.equal(quiet.data[PICKED], null);

  // Reverse order: the tidy writes first, then the person's pick lands and stays.
  const rev = store("x");
  updatePick(tidy, rev.put, rev.get);
  writePick("p", rev.put, rev.get);
  assert.equal(rev.data[PICKED], "p");

  // And a person's pick racing a tidy that already moved the key is re-read, then written.
  const raced = store("x", (data) => {
    data[PICKED] = null; // the tidy dropped "x" after the person read it
  });
  assert.equal(writePick("p", raced.put, raced.get), "p");
  assert.equal(raced.data[PICKED], "p");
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
