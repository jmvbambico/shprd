// Each task status maps to one shared colour token, the same for the Tasks list,
// the Graph, and the Agents and Spaces panes.

import test from "node:test";
import assert from "node:assert/strict";

import { look } from "../mods/lib/board.js";
import { agentLook } from "../mods/lib/tree.js";
import { statusColor, statusColors, tone } from "../mods/lib/tokens.js";

const task = (status, extra = {}) => ({ derived: { status, ...extra } });

test("each status maps to its token", () => {
  assert.equal(look(task("done")).color, "done");
  assert.equal(look(task("ready")).color, "done");
  assert.equal(look(task("working")).color, "working");
  assert.equal(look(task("merging")).color, "done");
  assert.equal(look(task("needs_you", { need: "stopped" })).color, "waiting");
  assert.equal(statusColor({ status: "failed", derived: { status: "merging" } }), "done");
  assert.equal(statusColor({ status: "failed", derived: { status: "needs_you", for_you: false } }), "waiting");
  assert.equal(look(task("needs_you", { need: "asks", for_you: false })).color, "waiting");
  assert.equal(look(task("needs_you", { need: "attention" })).color, "waiting");
  for (const grey of ["queued", "to_do", "scheduled"]) assert.equal(look(task(grey)).color, undefined);
});

test("the agents pane draws with the same tokens", () => {
  assert.equal(agentLook({ state: "done" }).color, "done");
  assert.equal(agentLook({ state: "working" }).color, "working");
  assert.equal(agentLook({ state: "needs_you" }).color, "waiting");
});

test("the tokens resolve in both themes and are in tone()", () => {
  for (const dark of [true, false]) {
    const set = tone({ dark });
    for (const key of Object.keys(statusColors({ dark }))) assert.match(set[key], /^#[0-9a-f]{6}$/);
    assert.equal(set.done, set.green);
    // dagr's own values (herdr-dagr src/style.rs): WORKING 81 = #5fd7ff, FAILED 167 = #d75f5f.
    assert.equal(set.working, dark ? "#5fd7ff" : "#0284c7");
    assert.equal(set.failed, dark ? "#d75f5f" : "#c0392b");
    assert.equal(set.waiting, set.amber);
  }
});

test("one table: the desktop STATUS is the generated table, and its tone is its token's colour", async () => {
  const { STATUS, STATUS_COLOR } = await import("../mods/lib/tokens.js");
  const { STATUS_TABLE } = await import("../mods/lib/status-table.js");
  assert.equal(STATUS, STATUS_TABLE);
  assert.equal(STATUS.working.tone, "sky");
  assert.equal(STATUS.needs_you.tone, "amber");
  for (const [name, row] of Object.entries(STATUS)) {
    const token = { sky: "working", amber: "waiting", green: "done" }[row.tone];
    assert.equal(STATUS_COLOR[name], token, name);
  }
});

test("a pill's counts: working is sky, needs you is amber, ready green", async () => {
  const { pillCounts } = await import("../mods/lib/tabstrip.js");
  const rows = [
    { status: "working", tone: "sky" },
    { status: "needs_you", tone: "amber" },
    { status: "ready", tone: "green" },
    { status: "queued", tone: "dim" },
  ];
  assert.deepEqual(pillCounts(rows), { total: 4, working: 1, needs: 1, ready: 1 });
});

test("isLive is not-dropped; a finished task stays drawn but is over", async () => {
  const { isLive, isOver } = await import("../mods/lib/board.js");
  assert.equal(isLive({ status: "dropped" }), false);
  assert.equal(isLive({ status: "integrated", derived: { status: "done" } }), true);
  assert.equal(isOver({ status: "integrated" }), true);
  assert.equal(isOver({ status: "working", derived: { status: "working" } }), false);
});
