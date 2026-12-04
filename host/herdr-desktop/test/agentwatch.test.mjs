// A change in Herdr's own agent state is read at once, without waiting for a poll
// interval (SHP-213): the Agents pane and the tab bar notice it when they render.

import test from "node:test";
import assert from "node:assert/strict";

import * as herdr from "herdr";
import { agentSignature, agentsMoved } from "../mods/lib/agentwatch.js";

const agent = (over = {}) => ({ address: "t1", status: "working", since: 100, seq: 1, pinned: false, ...over });

test("the signature moves with status, since, seq and pin", () => {
  const base = agentSignature([agent()]);
  assert.equal(agentSignature([agent()]), base);
  for (const over of [{ status: "done" }, { since: 200 }, { seq: 2 }, { pinned: true }]) {
    assert.notEqual(agentSignature([agent(over)]), base);
  }
});

test("the first note is a baseline; a later change says moved once", () => {
  const owner = {};
  assert.equal(agentsMoved(owner, [agent()]), false);
  assert.equal(agentsMoved(owner, [agent()]), false);
  assert.equal(agentsMoved(owner, [agent({ status: "done", since: 300 })]), true);
  assert.equal(agentsMoved(owner, [agent({ status: "done", since: 300 })]), false);
});

test("the Agents pane reads the board when Herdr's agents change, with no timer tick", async () => {
  const { default: Agents } = await import("../mods/shprd-agents/main.js");
  const pane = new Agents();
  let spawned = 0;
  let refreshed = 0;
  pane.cx = { notify() {}, spawn: (job) => { spawned += 1; job(); } };
  pane.refresh = async () => { refreshed += 1; };
  pane.state = { tasks: [], live_agents: [], spaces: [] };
  pane.icons = {};
  herdr.setAgents([agent()]);
  pane.render();
  assert.equal(refreshed, 0, "the first draw is the baseline");
  herdr.setAgents([agent({ status: "done", since: 500, seq: 2 })]);
  pane.render();
  assert.equal(refreshed, 1, "a state change reads the board on the next draw");
  pane.render();
  assert.equal(refreshed, 1, "a draw with nothing new reads nothing");
});

test("the Agents pane's own timer is a slow floor", async () => {
  const { BEAT_MS } = await import("../mods/shprd-agents/main.js");
  assert.ok(BEAT_MS >= 30_000);
});

test("the tab bar looks when Herdr's agents change, with no timer tick", async () => {
  const { default: Tabs } = await import("../mods/shprd-tabs/main.js");
  herdr.reset();
  const bar = new Tabs();
  let looked = 0;
  bar.cx = { notify() {}, spawn: (job) => { job(); } };
  bar.look = () => { looked += 1; };
  bar.sweptActive = null;
  herdr.setAgents([agent()]);
  bar.render();
  const base = looked;
  bar.render();
  assert.equal(looked, base, "nothing moved: no look");
  herdr.setAgents([agent({ status: "blocked", since: 900, seq: 3 })]);
  bar.render();
  assert.equal(looked, base + 1, "a state change looks on the next draw");
});
