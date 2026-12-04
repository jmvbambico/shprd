// The pane header's fitting rule and the folder/branch reading (SHP-218).
import test from "node:test";
import assert from "node:assert/strict";

import { fitHeader, midCut } from "../mods/lib/panehead.js";

const base = { name: "Claude", folder: "~/projects/shprd/worktrees/SHP-218", branch: "shprd/m13.5/SHP-218", state: "Working…", switchWidth: 104 };

test("full width shows everything whole", () => {
  const f = fitHeader({ ...base, width: 900 });
  assert.equal(f.folder, base.folder);
  assert.equal(f.branch, "⎇ shprd/m13.5/SHP-218");
  assert.equal(f.stateIconOnly, false);
});

test("a medium width shortens the folder from the middle first", () => {
  const f = fitHeader({ ...base, width: 560 });
  assert.ok(f.folder.includes("…") && f.folder.startsWith("~/") && f.folder.endsWith("218"));
  assert.equal(f.branch, "⎇ shprd/m13.5/SHP-218");
  assert.equal(f.stateIconOnly, false);
});

test("a narrow width shortens the branch after the folder is at its floor", () => {
  const f = fitHeader({ ...base, width: 400 });
  assert.ok(f.branch.includes("…"));
  assert.ok(f.folder.length <= 6);
  assert.equal(f.stateIconOnly, false);
});

test("the narrowest width turns the state to its icon; name and switch are never cut", () => {
  const f = fitHeader({ ...base, width: 300 });
  assert.equal(f.stateIconOnly, true);
  assert.equal(midCut("abcdefghij", 5), "ab…ij");
});

test("no branch and no state draw only the folder", () => {
  const f = fitHeader({ ...base, branch: "", state: "", width: 900 });
  assert.equal(f.branch, "");
  assert.equal(f.stateIconOnly, false);
});

test("a detached HEAD reads as the short commit, a branch by name", async () => {
  const { gitBranch } = await import("../mods/lib/client.js");
  const files = { "/d/.git/HEAD": "0123456789abcdef0123456789abcdef01234567\n", "/b/.git/HEAD": "ref: refs/heads/feat/x\n" };
  const read = async (p) => (p in files ? files[p] : Promise.reject(new Error("no")));
  assert.equal(await gitBranch("/d", read), "0123456");
  assert.equal(await gitBranch("/b", read), "feat/x");
});
