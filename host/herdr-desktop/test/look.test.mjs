// Unit tests for the window's look (M11 U8): the icon set is all there, the pie
// steps by five, a toast's expiry is held while the pointer is on it, and a pane
// header writes the home folder as `~`.
//
//   node --import ./test/boot.mjs --test test/

import test from "node:test";
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import * as herdr from "herdr";
import { iconFile, pieFile } from "../mods/lib/panel.js";
import { progressOf } from "../mods/lib/board.js";
import Pane from "../mods/shprd-pane/main.js";
import { record, walk } from "./stub-gpui.js";
import Toasts from "../mods/shprd-toasts/main.js";
import { newsItems } from "../mods/lib/toasts.js";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");

test("every icon the window draws is shipped", () => {
  const names = [
    "settings", "shprd-mark", "plug", "monitor", "branch", "plus", "search", "chevron-down",
    "split-right", "split-down", "zoom", "unzoom", "x", "spinner", "circle", "queued",
    "scheduled", "off", "tick", "merging",
  ];
  for (const name of names) {
    assert.ok(existsSync(join(root, iconFile(name))), `${name}.svg is under mods/shprd-tabs/icons`);
  }
  for (let pct = 5; pct <= 100; pct += 5) {
    assert.ok(existsSync(join(root, pieFile(pct))), `pie/${pct}.svg`);
  }
});

test("the pie fills in steps of five, at least five, half when there is no progress", () => {
  assert.ok(pieFile(62).endsWith("/pie/60.svg"));
  assert.ok(pieFile(63).endsWith("/pie/65.svg"));
  assert.ok(pieFile(0).endsWith("/pie/5.svg"));
  assert.ok(pieFile(250).endsWith("/pie/100.svg"));
  assert.ok(pieFile(null).endsWith("/pie/50.svg"));
  assert.ok(pieFile(undefined).endsWith("/pie/50.svg"));
});

test("a task's progress is the percent its last status reported", () => {
  assert.equal(progressOf({ last_status: { progress: 40 } }), 40);
  assert.equal(progressOf({ last_status: {} }), null);
  assert.equal(progressOf({ last_status: { progress: -1 } }), null);
  assert.equal(progressOf(null), null);
});

test("a toast's time stops while the pointer is on it, and none loses any", () => {
  const view = new Toasts();
  view.items = [{ id: "a", at: 1_000 }];
  view.hovered = null;
  view.frozen = null;
  const real = Date.now;
  try {
    Date.now = () => 5_000;
    view.hover("a", true, null);
    Date.now = () => 9_000;
    assert.equal(view.clock(), 5_000, "the clock stood still at the pointer's arrival");
    view.hover("a", false, null);
    assert.equal(view.items[0].at, 5_000, "the held 4 s are given back");
    assert.equal(view.frozen, null);
  } finally {
    Date.now = real;
  }
});

test("a dismissed toast under the pointer lets time go on", () => {
  const view = new Toasts();
  view.items = [{ id: "a", at: 1_000 }];
  view.dismissed = new Set();
  view.hovered = null;
  view.frozen = null;
  view.hover("a", true, null);
  view.dismiss("a", null);
  assert.equal(view.frozen, null);
  assert.equal(view.hovered, null);
});

test("a pane header writes the home folder as ~", () => {
  herdr.reset();
  herdr.setHome("/Users/someone");
  const pane = new Pane();
  assert.equal(pane.short("/Users/someone"), "~");
  assert.equal(pane.short("/Users/someone/dev/shop"), "~/dev/shop");
  assert.equal(pane.short("/srv/other"), "/srv/other");
  assert.equal(pane.short(null), "");
});

test("toasts are one card: no frame or background each, a divider between them", () => {
  const view = new Toasts();
  const now = Date.now();
  view.items = ["a", "b", "c"].map((id) => ({ id, title: id, at: now, level: "info" }));
  view.dismissed = new Set();
  view.hovered = null;
  view.frozen = null;
  record(true);
  try {
    const column = view.render({ notify() {} });
    const nodes = walk(column);
    const toasts = nodes.filter((n) => String(n.idv).startsWith("toast-") && !String(n.idv).startsWith("toast-x-"));
    assert.equal(toasts.length, 3);
    const names = (n) => n.calls.map((c) => c[0]);
    for (const n of nodes) {
      assert.ok(!names(n).includes("bg") || n.idv === null || !String(n.idv).startsWith("toast-"), "no toast background");
      assert.ok(!names(n).includes("border_1"), "no frame");
    }
    assert.ok(!names(nodes[0]).includes("gap"), "no gap between toasts");
    // The mod's tone dot is the only .bg inside a toast; the toast itself has none.
    assert.ok(toasts.every((n) => !names(n).includes("bg")));
    assert.ok(toasts.slice(1).every((n) => names(n).includes("border_t")), "a divider above each later toast");
    assert.ok(!names(toasts[0]).includes("border_t"), "none above the first");
  } finally {
    record(false);
  }
});

test("absorb does not bring back a dismissed pass toast while the error stands, and shows a changed one", () => {
  const view = new Toasts();
  view.items = [];
  view.dismissed = new Set();
  const state = (error, at) => ({
    seq: 1,
    tasks: [],
    last_tick: { at_ms: at, steps: 1, failed: [{ step: "land", task: "T1", error }] },
  });
  view.absorb([], state("conflict", 1000));
  assert.equal(view.items.length, 1);
  const id = view.items[0].id;
  view.dismissed.add(id);
  for (const at of [2000, 3000, 4000]) view.absorb([], state("conflict", at));
  assert.equal(view.items.length, 1, "later passes with the same error add nothing");
  assert.equal(view.items[0].id, id);
  assert.equal(visibleCount(view), 0, "the dismissed toast stays gone");
  view.absorb([], state("forge down", 5000));
  assert.equal(view.items.length, 2, "a changed error is a new toast");
});

function visibleCount(view) {
  return view.items.filter((item) => !view.dismissed.has(item.id)).length;
}

test("D4: a needs-you toast opens the task's own tab, never a command of a mod that may not be loaded", () => {
  herdr.reset();
  const view = new Toasts();
  view.state = {
    seq: 1,
    tasks: [{ id: "T7", title: "shprd test", space: "s1", derived: { status: "needs_you" } }],
    spaces: [],
  };
  view.open({ level: "warning", task: "T7", id: "news:1" });
  const names = herdr.RUNS.map((call) => call.name);
  assert.ok(!names.some((name) => name.startsWith("shprd-")), `no cross-mod command: ${names.join(", ")}`);
  assert.ok(names.includes("tab.new") || names.includes("tab.select"), `the task's tab opens: ${names.join(", ")}`);
  const opened = herdr.RUNS.find((call) => call.name === "tab.new");
  assert.equal(opened?.args?.mod, "shprd-chat", "the tab is the task's chat");
});

test("no mod calls another mod's command (AGENTS.md: it may not be the shown child)", async () => {
  const { readdirSync, readFileSync } = await import("node:fs");
  const mods = join(root, "mods");
  for (const name of readdirSync(mods).filter((entry) => entry.startsWith("shprd-"))) {
    const file = join(mods, name, "main.js");
    if (!existsSync(file)) continue;
    const code = readFileSync(file, "utf8")
      .split("\n")
      .filter((line) => !/^\s*(\/\/|\*)/.test(line))
      .join("\n");
    assert.doesNotMatch(code, /\brun\(\s*["'`]shprd-/, `${name}/main.js calls a shprd mod's command`);
  }
});

test("D8: the news cursor is kept across a lost service and a switch of repository", () => {
  const view = new Toasts();
  view.cursors = new Map();
  view.dir = null;
  view.since = null;
  view.switchRepo("/state/a");
  view.since = 40; // read up to 40 in repository a
  view.forget(); // the service restarted: the board goes, the cursor stays
  assert.equal(view.since, 40, "a restart keeps the cursor, so news written meanwhile is told");
  view.switchRepo("/state/b");
  assert.equal(view.since, null, "a repository never read starts at its own board");
  view.since = 7;
  view.switchRepo("/state/a");
  assert.equal(view.since, 40, "back in a, the news since 40 is asked for again");
  view.switchRepo("/state/b");
  assert.equal(view.since, 7);
});

test("D7: a standing failure is not told again once its toast has left the list", () => {
  const view = new Toasts();
  view.items = [];
  view.dismissed = new Set();
  view.passTold = new Map();
  const failing = (at, error = "conflict") => ({
    seq: 1,
    tasks: [],
    last_tick: { at_ms: at, steps: 1, failed: [{ step: "start", task: "T1", error }] },
  });
  view.absorb([], failing(1000));
  assert.equal(view.items.length, 1);
  // The item leaves the list (120 s old, or pushed out by newer news)...
  view.items = [];
  for (const at of [2000, 3000]) view.absorb([], failing(at));
  assert.equal(view.items.length, 0, "...and the same standing failure is not told as new");
  // A pass that failed nothing ends it; the same failure later is news again.
  view.absorb([], { seq: 2, tasks: [], last_tick: { at_ms: 4000, steps: 1, failed: [] } });
  view.absorb([], failing(5000));
  assert.equal(view.items.length, 1);
  // A different failure is told at once.
  view.absorb([], failing(6000, "forge down"));
  assert.equal(view.items.length, 2);
});

test("ND24: two repositories with standing failures are each told once, and a passed gate's old event is not news", () => {
  const view = new Toasts();
  view.items = [];
  view.dismissed = new Set();
  const failing = (task) => ({ seq: 1, tasks: [], last_tick: { at_ms: 1, steps: 1, failed: [{ step: "start", task, error: "x" }] } });
  view.dir = "/state/a";
  view.absorb([], failing("T1"));
  view.dir = "/state/b";
  view.absorb([], failing("T2"));
  assert.equal(view.items.length, 2);
  view.items = [];
  view.dir = "/state/a";
  view.absorb([], failing("T1"));
  view.dir = "/state/b";
  view.absorb([], failing("T2"));
  assert.equal(view.items.length, 0, "switching back and forth tells nothing again");
  // A replayed gate_failed whose gate has since passed.
  const passed = { tasks: [{ id: "T9", attempts: [{ gates: [{ gate: "review", passed: true }] }] }] };
  assert.deepEqual(newsItems([{ seq: 5, kind: "gate_failed", task: "T9" }], passed), []);
});

test("MD6: a board that moved on the reader's token brings the events with it, so the toasts need no fast poll of their own", async () => {
  const view = new Toasts();
  view.items = [];
  view.dismissed = new Set();
  view.passTold = new Map();
  view.since = 3;
  const asked = [];
  view.client = {
    state: async () => ({ seq: 9, version: "v2", tasks: [] }),
    changes: async (since, wait) => {
      asked.push([since, wait]);
      return { seq: 9, events: [] };
    },
  };
  const cx = { spawn: (f) => f(), notify() {} };
  view.reload(cx);
  await new Promise((r) => setTimeout(r, 10));
  assert.deepEqual(asked, [[3, 0]], "the events since the cursor are read once, at once");
  assert.equal(view.since, 9);
  assert.equal(view.state.version, "v2");
});
