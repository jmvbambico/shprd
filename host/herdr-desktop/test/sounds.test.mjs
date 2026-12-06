// SHP-286: the event-to-sound rules — which sound, once per event, never for
// history, rate limited, quiet on the task's own thread, and both switches.

import test from "node:test";
import assert from "node:assert/strict";

import * as herdr from "herdr";
import Toasts from "../mods/shprd-toasts/main.js";
import {
  MIN_GAP_MS,
  arm,
  createGate,
  focusedTask,
  herdrSoundsOn,
  shprdSoundsOn,
  take,
  wanted,
} from "../mods/lib/sounds.js";

const attempt = (n = 1) => ({ n, report: { status: "completed" }, gates: [] });
const needsYou = (id) => ({
  id,
  status: "failed",
  derived: { status: "needs_you", need: "accept", reason: "Touches protected paths", for_you: true },
});
const ready = (id) => ({ id, status: "passed", derived: { status: "ready", for_you: true }, attempts: [attempt()] });
const waitingOnReview = (id) => ({
  id,
  status: "reported",
  derived: { status: "reviewing", for_you: false },
  attempts: [attempt()],
});
const state = (...tasks) => ({ seq: 100, tasks });
const ev = (seq, kind, task) => ({ seq, kind, task });
const ctx = (over = {}) => ({ now: 1_000_000, on: true, focusedTask: "", ...over });

test("a needs-you card, a ready task and a failed gate are blocked; a landing is done", () => {
  const board = state(needsYou("T1"), ready("T2"), { id: "T3", derived: { status: "working" }, attempts: [attempt()] });
  const asks = wanted([ev(1, "escalated", "T1"), ev(2, "reported", "T2"), ev(3, "task_landed", "T3")], board);
  assert.deepEqual(asks.map((a) => [a.task, a.kind]), [["T1", "blocked"], ["T2", "blocked"], ["T3", "done"]]);
});

test("a hand-in that needs nothing from the person is done", () => {
  const asks = wanted([ev(5, "reported", "T4")], state(waitingOnReview("T4")));
  assert.deepEqual(asks.map((a) => [a.task, a.kind]), [["T4", "done"]]);
});

test("a card the coordinator settles, a finished task and a non-completed report make no sound", () => {
  const operational = { id: "T7", derived: { status: "needs_you", for_you: false } };
  const over = { id: "T8", status: "integrated", derived: { status: "done" }, attempts: [attempt()] };
  const blocked = { ...ready("T9"), attempts: [{ n: 1, report: { status: "blocked" } }] };
  assert.deepEqual(wanted([ev(1, "escalated", "T7"), ev(2, "reported", "T8"), ev(3, "reported", "T9")], state(operational, over, blocked)), []);
  assert.deepEqual(wanted([ev(4, "task_added", "T1"), ev(5, "spawned", "T1")], state(ready("T1"))), []);
});

test("one hand-in told by several events is one sound", () => {
  const board = state(ready("T2"));
  const asks = wanted([ev(1, "reported", "T2"), ev(2, "gate_passed", "T2")], board);
  assert.equal(new Set(asks.map((a) => a.key)).size, 1);
  const gate = createGate();
  assert.deepEqual(take(gate, asks, ctx()), ["blocked"]);
});

test("an event sounds once: a replayed batch adds nothing", () => {
  const gate = createGate();
  const asks = wanted([ev(1, "task_landed", "T1")], state());
  assert.deepEqual(take(gate, asks, ctx()), ["done"]);
  assert.deepEqual(take(gate, asks, ctx({ now: 2_000_000 })), []);
});

test("events at or before the floor (startup, reconnect) are history", () => {
  const gate = createGate();
  arm(gate, 10);
  const asks = wanted([ev(9, "task_landed", "T1"), ev(10, "task_landed", "T2"), ev(11, "task_landed", "T3")], state());
  assert.deepEqual(take(gate, asks, ctx()), ["done"]);
  arm(gate, 5);
  assert.equal(gate.floor, 10, "the floor only rises");
});

test("several landing together are one sound per kind per gap", () => {
  const gate = createGate();
  const asks = wanted([ev(1, "task_landed", "T1"), ev(2, "task_landed", "T2"), ev(3, "task_landed", "T3")], state());
  assert.deepEqual(take(gate, asks, ctx()), ["done"]);
  const later = wanted([ev(4, "task_landed", "T4")], state());
  assert.deepEqual(take(gate, later, ctx({ now: 1_000_000 + MIN_GAP_MS - 1 })), []);
  const after = wanted([ev(5, "task_landed", "T5")], state());
  assert.deepEqual(take(gate, after, ctx({ now: 1_000_000 + MIN_GAP_MS })), ["done"]);
  // The two kinds have their own clocks.
  const board = state(needsYou("T6"));
  assert.deepEqual(take(gate, wanted([ev(6, "escalated", "T6")], board), ctx({ now: 1_000_001 })), ["blocked"]);
});

test("no sound while the window is on that task's thread; other tasks still sound", () => {
  const gate = createGate();
  const asks = wanted([ev(1, "task_landed", "T1"), ev(2, "task_landed", "T2")], state());
  assert.deepEqual(take(gate, asks, ctx({ focusedTask: "T1" })), ["done"]);
  // The quiet one is told, not held back to sound later.
  assert.deepEqual(take(gate, asks, ctx({ now: 9_000_000 })), []);
});

test("both switches: shprd's and Herdr's", () => {
  assert.equal(herdrSoundsOn({}), true);
  assert.equal(herdrSoundsOn({ sounds: { enabled: false } }), false);
  assert.equal(shprdSoundsOn({ values: [] }), true);
  assert.equal(shprdSoundsOn({ values: [{ key: "sounds.enabled", value: true }] }), true);
  assert.equal(shprdSoundsOn({ values: [{ key: "sounds.enabled", value: false }] }), false);
  const gate = createGate();
  assert.deepEqual(take(gate, wanted([ev(1, "task_landed", "T1")], state()), ctx({ on: false })), []);
});

test("focusedTask needs an active, visible window on a task's space", () => {
  const tasks = new Map([["T1", { active: true }], ["T2", { active: false }]]);
  assert.equal(focusedTask({ active: true, visible: true }, tasks), "T1");
  assert.equal(focusedTask({ active: false, visible: true }, tasks), "");
  assert.equal(focusedTask({ active: true, visible: false }, tasks), "");
  assert.equal(focusedTask(null, tasks), "");
  assert.equal(focusedTask({ active: true, visible: true }, new Map([["T2", { active: false }]])), "");
});

/** The mod's `sound` with a fake copy: a service whose settings say `shprd`. */
function mod(shprd) {
  const self = Object.create(Toasts.prototype);
  self.dir = "/repo";
  self.gates = new Map();
  self.client = { settings: async () => ({ values: [{ key: "sounds.enabled", value: shprd }] }) };
  return self;
}

test("the mod plays blocked for a needs-you event and done for a landing", async () => {
  herdr.reset();
  const self = mod(true);
  const board = state(needsYou("T1"));
  await self.sound([ev(1, "escalated", "T1")], board);
  await self.sound([ev(2, "task_landed", "T2")], board);
  assert.deepEqual(herdr.PLAYED, ["blocked", "done"]);
  await self.sound([ev(2, "task_landed", "T2")], board);
  assert.deepEqual(herdr.PLAYED, ["blocked", "done"], "a repeat of the same event is silent");
});

test("the mod stays quiet when shprd's or Herdr's sounds are off", async () => {
  herdr.reset();
  await mod(false).sound([ev(1, "task_landed", "T1")], state());
  herdr.setSettings({ sounds: { enabled: false } });
  await mod(true).sound([ev(1, "task_landed", "T1")], state());
  assert.deepEqual(herdr.PLAYED, []);
});

test("the mod stays quiet on the task's own thread", async () => {
  herdr.reset();
  herdr.setSpaces([{ id: "s1", name: "shprd · repo · run1 · T1", active: true }]);
  await mod(true).sound([ev(1, "task_landed", "T1")], state());
  assert.deepEqual(herdr.PLAYED, []);
});

test("the Settings Sounds row reads sounds.enabled (on by default) and Herdr's own switch", async () => {
  const { soundsRow, SOUNDS_ABOUT } = await import("../mods/lib/settings.js");
  assert.deepEqual(soundsRow({ values: [] }, {}), { on: true, herdrOn: true });
  assert.deepEqual(soundsRow(null, undefined), { on: true, herdrOn: true });
  assert.deepEqual(soundsRow({ values: [{ key: "sounds.enabled", value: false }] }, { sounds: { enabled: false } }), {
    on: false,
    herdrOn: false,
  });
  assert.match(SOUNDS_ABOUT, /needs you|Accept/);
});
