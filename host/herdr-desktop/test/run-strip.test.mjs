// The run strip (SHP-8): one row under the header with a dot, the run id, a state
// word and one action, for start, pause, resume, close and end; the no-run block;
// and the confirms inline under the strip.
//
//   node --import ./test/boot.mjs --test test/

import test, { afterEach } from "node:test";
import assert from "node:assert/strict";

import * as herdr from "herdr";
import { record, walk } from "gpui-kit";
import { inputState } from "./stub-gpui.js";
import Tasks from "../mods/shprd-tasks/main.js";
import { RepoCache } from "../mods/lib/client.js";
import { PAUSED_NOTE, runStrip } from "../mods/lib/board.js";
import { tasksMenu } from "../mods/lib/menu.js";

afterEach(() => herdr.setSpaces([]));

const RUN = { id: "r7", repo: "/work/shop", base_branch: "main", integration_branch: "integration/r7" };
const T = (id, status = "working") => ({ id, status, derived: { status } });

/** A pane over one board, as `init` would make it. */
function pane(state, calls = []) {
  herdr.SHARED.clear();
  herdr.setSpaces([{ folder: "/work/shop", active: true }]);
  const view = new Tasks();
  view.cx = { notify() {}, timer: { after() {} } };
  view.cache = new RepoCache();
  view.shownKey = view.cache.key();
  view.counts = new Map();
  view.busy = new Map();
  view.failure = null;
  view.actionError = null;
  Object.assign(view, { startProposal: null, startBusy: false, endingRun: null, endBusy: false });
  view.client = { folder: "/work/shop", action: async (body) => void calls.push(body) };
  view.refresh = async () => {};
  view.cache.set("/work/shop", { seq: 1, finished: false, paused: false, tasks: [T("SHP-4")], ...state });
  view.sync();
  Object.assign(view, {
    shut: new Set(),
    filter: "all",
    doneOpen: false,
    olderOpen: false,
    allDone: false,
    groupBy: "you",
    chips: [],
    view: "tasks",
    clearing: null,
    adding: false,
    searching: false,
    query: inputState({ placeholder: "Filter tasks" }),
    handle: {},
  });
  return view;
}

/** What render draws: the node ids and every word. */
function draw(view) {
  record(true);
  try {
    const nodes = walk(view.render());
    return { ids: nodes.map((n) => n.idv), text: JSON.stringify(nodes) };
  } finally {
    record(false);
  }
}

const LEAVES = [{ task: "SHP-4", status: "working", branch: "shprd/r7/SHP-4" }];

test("running: sky dot, Running, bordered Pause, End run… only in the ⋯ menu", () => {
  const view = pane({ run: RUN, run_end: { can_close: false, leaves: LEAVES } });
  const strip = runStrip(view.state);
  assert.deepEqual([strip.kind, strip.word, strip.tone, strip.action, strip.canEnd], ["running", "Running", "sky", "pause", true]);
  const { ids, text } = draw(view);
  assert.ok(ids.includes("tasks-run-strip") && ids.includes("tasks-pause"));
  assert.ok(!ids.includes("tasks-end-run") && !ids.includes("tasks-close-run"), "End run is not a strip button");
  assert.match(text, /r7/);
  assert.match(text, /Running/);
  assert.ok(!text.includes(PAUSED_NOTE));
});

test("paused: amber dot, Paused, solid Resume, the note under the strip", async () => {
  const calls = [];
  const view = pane({ run: RUN, paused: true, run_end: { can_close: false, leaves: LEAVES } }, calls);
  const strip = runStrip(view.state);
  assert.deepEqual([strip.kind, strip.word, strip.tone, strip.action], ["paused", "Paused", "amber", "resume"]);
  const { text } = draw(view);
  assert.match(text, /Resume/);
  assert.ok(text.includes("Paused. No new tasks start and nothing merges. Agents already working keep going."));
  await view.togglePause();
  assert.deepEqual(calls, [{ kind: "run.resume" }]);
});

test("the header has no Pause button and no Paused badge", () => {
  const view = pane({ run: RUN, paused: true });
  const { text } = draw(view);
  assert.equal((text.match(/"Paused"/g) ?? []).length, 1, "the state word only, no header badge");
});

test("all landed: green dot, Ready for you, Close run when can_close, End run… only with leaves", () => {
  let strip = runStrip(pane({ run: RUN, run_end: { can_close: true, leaves: [] } }).state);
  assert.deepEqual([strip.kind, strip.word, strip.tone, strip.action, strip.canEnd], ["landed", "Ready for you", "green", "close", false]);
  strip = runStrip(
    pane({ run: RUN, integration_pr: { base: "main", branch: "integration/r7", landed: 2 }, run_end: { can_close: false, leaves: LEAVES } }).state,
  );
  assert.deepEqual([strip.kind, strip.action, strip.canEnd], ["landed", null, true], "an integration PR set: no Close, End for what is left");
});

test("finished: dim dot, Finished, no Pause, End or Close; Start new run", () => {
  const view = pane({ run: RUN, finished: true, run_end: { can_close: true, leaves: LEAVES } });
  const strip = runStrip(view.state);
  assert.deepEqual([strip.kind, strip.word, strip.tone, strip.action, strip.canEnd], ["finished", "Finished", "dim", "start", false]);
  const { ids } = draw(view);
  assert.ok(!ids.includes("tasks-pause") && !ids.includes("tasks-close-run"));
  assert.ok(ids.includes("tasks-start-new-run"));
});

test("an old service with no run_end: no End and no Close", () => {
  const strip = runStrip(pane({ run: RUN }).state);
  assert.deepEqual([strip.canEnd, strip.action], [false, "pause"]);
  assert.deepEqual(tasksMenu({ menu: "group", items: [], group: false, end: strip.canEnd }), []);
});

test("no run: no strip, no Pause, no search or chips; a left-aligned block with Start run", async () => {
  const calls = [];
  const view = pane({ run: null }, calls);
  assert.equal(runStrip(view.state), null);
  let { ids, text } = draw(view);
  assert.ok(!ids.includes("tasks-run-strip") && !ids.includes("tasks-pause"));
  assert.ok(!text.includes("Filter tasks"), "no search box");
  assert.ok(text.includes("No run yet"));
  assert.ok(text.includes("A run is one batch of work. Start one and shprd begins on your tasks."));
  assert.ok(ids.includes("tasks-start-run"));
  // Pressing it swaps in place to the confirm; a double press sends one run.start.
  view.startProposal = "r99";
  ({ text, ids } = draw(view));
  assert.ok(text.includes("Start a new run?") && text.includes("integration/r99"));
  assert.ok(text.includes("Your release branch changes only when you approve the final pull request."));
  assert.ok(ids.includes("tasks-start-run-go") && ids.includes("tasks-start-run-cancel"));
  await Promise.all([view.startRun(), view.startRun()]);
  assert.deepEqual(calls, [{ kind: "run.start", run_id: "r99" }]);
});

test("Close run confirm sits under the strip and sends run.close; Cancel closes it", async () => {
  const calls = [];
  const view = pane({ run: RUN, run_end: { can_close: true, close_note: "every task landed straight into main", leaves: [] } }, calls);
  view.beginEndRun("close");
  const { text } = draw(view);
  assert.ok(text.includes("Close run r7? Every task landed or was dropped. Nothing is thrown away. every task landed straight into main."));
  view.cancelEndRun();
  assert.deepEqual(calls, []);
  view.beginEndRun("close");
  await view.submitEndRun();
  assert.deepEqual(calls, [{ kind: "run.close" }]);
});

test("End run confirm lists the tasks left and sends exactly those ids", async () => {
  const calls = [];
  const leaves = [...LEAVES, { task: "SHP-5", status: "reported", branch: "shprd/r7/SHP-5" }];
  const view = pane({ run: RUN, run_end: { can_close: false, leaves } }, calls);
  view.beginEndRun("end");
  const { text } = draw(view);
  assert.ok(text.includes("End run r7? 2 tasks aren't finished:"));
  assert.ok(text.includes("SHP-4, working") && text.includes("SHP-5, reported"));
  assert.ok(text.includes("Their work stays on their branches. Nothing is deleted."));
  await view.submitEndRun();
  assert.deepEqual(calls, [{ kind: "run.end", tasks: ["SHP-4", "SHP-5"] }]);
});

test("the ⋯ menu has a Run section, in the Graph too", () => {
  const rows = tasksMenu({ menu: "group", items: [{ key: "you", label: "For you" }], current: "you", group: true, end: true });
  assert.deepEqual(rows.map((r) => r.heading ?? r.label), ["Group by", "For you", "Run", "End run…"]);
  const graph = tasksMenu({ menu: "group", items: [], group: false, end: true });
  assert.deepEqual(graph.map((r) => r.heading ?? r.label), ["Run", "End run…"]);
  assert.deepEqual(graph[1].pick, { menu: "run", key: "end" });
});
