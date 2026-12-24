// The run status bar (SHP-28): pinned to the bottom of the pane, a progress line
// then a row with the state dot, one plain sentence and one button; End run and
// Close run in its ⋯ menu; no bar in a fresh space; the confirms inline above it.
//
//   node --import ./test/boot.mjs --test test/

import test, { afterEach } from "node:test";
import assert from "node:assert/strict";

import * as herdr from "herdr";
import { record, walk } from "gpui-kit";
import { inputState } from "./stub-gpui.js";
import Tasks from "../mods/shprd-tasks/main.js";
import { RepoCache } from "../mods/lib/client.js";
import { runStrip } from "../mods/lib/board.js";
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

const DONE = (id) => T(id, "done");

test("running: sky dot, 'Running · 1 of 3 landed', Pause; End run… only in the bar's ⋯ menu", () => {
  const view = pane({ run: RUN, tasks: [DONE("SHP-1"), T("SHP-4"), T("SHP-5", "to_do")], run_end: { can_close: false, leaves: LEAVES } });
  const strip = runStrip(view.state);
  assert.deepEqual([strip.kind, strip.word, strip.tone, strip.action, strip.canEnd, strip.total], ["running", "Running · 1 of 3 landed", "sky", "pause", true, 3]);
  assert.ok(Math.abs(strip.fill - 1 / 3) < 1e-9);
  const { ids, text } = draw(view);
  assert.ok(ids.includes("tasks-run-strip") && ids.includes("tasks-pause") && ids.includes("tasks-run-more"));
  assert.ok(!ids.includes("tasks-end-run") && !ids.includes("tasks-close-run") && !ids.includes("tasks-run-menu"));
  assert.match(text, /Running · 1 of 3 landed/);
  assert.ok(!/"r7"/.test(text), "no run id in the bar");
});

test("the bar is the last thing in the pane, below the list", () => {
  const view = pane({ run: RUN, run_end: { can_close: false, leaves: LEAVES } });
  const { ids } = draw(view);
  assert.ok(ids.indexOf("tasks-run-strip") > ids.indexOf("tasks-card") && ids.indexOf("tasks-run-strip") > ids.lastIndexOf("tasks-search"));
});

test("the ⋯ menu offers End run… and it opens the confirm", () => {
  const view = pane({ run: RUN, run_end: { can_close: false, leaves: LEAVES } });
  view.barMenu = true;
  assert.ok(draw(view).ids.includes("tasks-run-menu-end"));
  view.beginEndRun("end");
  assert.equal(view.barMenu, false);
  assert.ok(draw(view).text.includes("End run r7? 1 task isn't finished:"));
});

test("paused: amber dot, 'Paused · 1 of 3 landed', solid Resume; no note", async () => {
  const calls = [];
  const view = pane({ run: RUN, paused: true, tasks: [DONE("SHP-1"), T("SHP-4"), T("SHP-5")], run_end: { can_close: false, leaves: LEAVES } }, calls);
  const strip = runStrip(view.state);
  assert.deepEqual([strip.kind, strip.word, strip.tone, strip.action], ["paused", "Paused · 1 of 3 landed", "amber", "resume"]);
  const { text } = draw(view);
  assert.match(text, /Resume/);
  assert.ok(!text.includes("Agents already working keep going."));
  await view.togglePause();
  assert.deepEqual(calls, [{ kind: "run.resume" }]);
});

test("the header has no Pause button and no Paused badge", () => {
  const view = pane({ run: RUN, paused: true });
  const { text } = draw(view);
  assert.equal((text.match(/Paused/g) ?? []).length, 1, "the bar's sentence only, no header badge");
});

test("all landed: green, 'All 3 landed', Review PR with the pull request's address; Close run in the menu", () => {
  const pr = { base: "main", branch: "integration/r7", landed: 3, url: "https://example.test/pull/9" };
  let strip = runStrip(pane({ run: RUN, integration_pr: pr, run_end: { can_close: true, leaves: [] } }).state);
  assert.deepEqual([strip.kind, strip.word, strip.tone, strip.action, strip.canEnd, strip.canClose, strip.url, strip.fill], ["landed", "All 3 landed", "green", "review", false, true, pr.url, 1]);
  strip = runStrip(pane({ run: RUN, run_end: { can_close: true, leaves: [] } }).state);
  assert.deepEqual([strip.action, strip.canClose], ["close", false], "no pull request: Close run is the button");
  strip = runStrip(pane({ run: RUN, integration_pr: { ...pr, url: undefined }, run_end: { can_close: false, leaves: LEAVES } }).state);
  assert.deepEqual([strip.action, strip.url, strip.canEnd], ["review", null, true]);
});

test("Review PR is drawn as the primary button", () => {
  const pr = { base: "main", branch: "integration/r7", landed: 1, url: "https://example.test/pull/9" };
  const view = pane({ run: RUN, tasks: [DONE("SHP-1")], integration_pr: pr });
  const nodes = (record(true), walk(view.render()));
  record(false);
  assert.ok(nodes.some((n) => n.idv === "tasks-review-pr"));
  assert.match(JSON.stringify(nodes), /Review PR/);
});

test("finished: grey, 'Earlier run · 2 landed', full line, Start fresh; no Pause, End or Close", () => {
  const view = pane({ run: RUN, finished: true, tasks: [DONE("SHP-1"), DONE("SHP-2")], run_end: { can_close: true, leaves: LEAVES } });
  const strip = runStrip(view.state);
  assert.deepEqual([strip.kind, strip.word, strip.tone, strip.action, strip.canEnd, strip.fill], ["finished", "Earlier run · 2 landed", "dim", "start", false, 1]);
  const { ids } = draw(view);
  assert.ok(!ids.includes("tasks-pause") && !ids.includes("tasks-close-run") && !ids.includes("tasks-run-more"));
  assert.ok(ids.includes("tasks-start-new-run"));
});

test("an old service with no run_end: no End and no Close", () => {
  const strip = runStrip(pane({ run: RUN }).state);
  assert.deepEqual([strip.canEnd, strip.action], [false, "pause"]);
  assert.deepEqual(tasksMenu({ menu: "group", items: [], group: false, end: strip.canEnd }), []);
});

test("no run: no bar, no Pause, no search or chips, and no Start run: the first message or task opens the run", () => {
  const calls = [];
  const view = pane({ run: null }, calls);
  assert.equal(runStrip(view.state), null);
  const { ids, text } = draw(view);
  assert.ok(!ids.includes("tasks-run-strip") && !ids.includes("tasks-pause"));
  assert.ok(!text.includes("Filter tasks"), "no search box");
  assert.ok(!ids.includes("tasks-run-bar"), "a fresh space has no bar");
  assert.ok(text.includes("No tasks yet. Tell the coordinator what you want built."));
  assert.ok(!ids.includes("tasks-start-run") && !ids.includes("tasks-start-run-go"));
  assert.deepEqual(calls, []);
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

test("the End run confirm belongs to its space: another space shows none, and coming back restores it", () => {
  const view = pane({ run: RUN, run_end: { can_close: false, leaves: LEAVES } });
  const other = { run: { ...RUN, id: "r8", repo: "/work/blog" }, tasks: [T("SHP-9")], run_end: { can_close: false, leaves: [] } };
  view.cache.set("/work/blog", { seq: 1, finished: false, paused: false, ...other });
  view.beginEndRun("end");
  view.endBusy = true;
  view.busy.set("SHP-4", { id: "pause", label: "Sending…" });
  assert.ok(draw(view).text.includes("End run r7?"));

  herdr.setSpaces([
    { folder: "/work/shop", active: false },
    { folder: "/work/blog", active: true },
  ]);
  const away = draw(view);
  assert.equal(view.endingRun, null);
  assert.equal(view.endBusy, false);
  assert.equal(view.busy.size, 0);
  assert.ok(!away.ids.includes("end-go") && !away.text.includes("End run r7?") && !away.text.includes("isn't finished"));

  herdr.setSpaces([
    { folder: "/work/shop", active: true },
    { folder: "/work/blog", active: false },
  ]);
  assert.ok(draw(view).text.includes("End run r7?"));
  assert.equal(view.endingRun, "end");
  assert.ok(view.busy.has("SHP-4"));
});

test("a confirm answered after the person moved on settles in its own space only", async () => {
  const view = pane({ run: RUN, run_end: { can_close: false, leaves: LEAVES } });
  view.cache.set("/work/blog", { seq: 1, finished: false, paused: false, run: { ...RUN, id: "r8" }, tasks: [T("SHP-9")], run_end: { can_close: false, leaves: [] } });
  view.beginEndRun("end");
  let release;
  view.client.action = () => new Promise((resolve) => (release = resolve));
  const sending = view.submitEndRun();
  herdr.setSpaces([
    { folder: "/work/shop", active: false },
    { folder: "/work/blog", active: true },
  ]);
  view.sync();
  view.beginEndRun("close");
  release();
  await sending;
  assert.equal(view.endingRun, "close", "the other space's confirm is untouched");
  herdr.setSpaces([
    { folder: "/work/shop", active: true },
    { folder: "/work/blog", active: false },
  ]);
  view.sync();
  assert.equal(view.endingRun, null, "the answered confirm closed in its own space");
  assert.equal(view.endBusy, false);
});

test("an Opening… pill released after a space switch clears in its own space, not the one shown", () => {
  const view = pane({ run: RUN, run_end: { can_close: false, leaves: LEAVES } });
  view.cache.set("/work/blog", { seq: 1, finished: false, paused: false, run: { ...RUN, id: "r8" }, tasks: [T("SHP-9")], run_end: { can_close: false, leaves: [] } });
  const shopBusy = view.busy;
  shopBusy.set("SHP-4", { id: "accept", label: "Opening…" });
  herdr.setSpaces([
    { folder: "/work/shop", active: false },
    { folder: "/work/blog", active: true },
  ]);
  view.sync();
  assert.notEqual(view.busy, shopBusy);
  view.busy.set("SHP-4", { id: "pause", label: "Sending…" });
  shopBusy.delete("SHP-4"); // what the release timer does: on the map the click used
  assert.ok(view.busy.has("SHP-4"), "the other space's pill is untouched");
  herdr.setSpaces([
    { folder: "/work/shop", active: true },
    { folder: "/work/blog", active: false },
  ]);
  view.sync();
  assert.ok(!view.busy.has("SHP-4"), "the pill is gone in the space that set it");
});
