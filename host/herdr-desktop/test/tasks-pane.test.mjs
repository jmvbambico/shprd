// The Tasks pane across a switch of space and a press (SHPR-78): each repository's
// last board is kept and shown at once, "Loading tasks…" only where tasks are
// known to exist, an empty repository says so at once, and a pressed pill is busy
// until the service has answered.
//
//   node --import ./test/boot.mjs --test test/

import test, { afterEach } from "node:test";
import assert from "node:assert/strict";

import * as herdr from "herdr";
import { record, walk } from "gpui-kit";
import { ScrollHandle, click, inputState } from "./stub-gpui.js";
import Tasks from "../mods/shprd-tasks/main.js";
import Chat from "../mods/shprd-chat/main.js";
import { empty as emptyChat } from "../mods/lib/chat.js";
import { RepoCache } from "../mods/lib/client.js";
import { paneState } from "../mods/lib/board.js";
import { tasksMenu } from "../mods/lib/menu.js";

// The window's space list is shared module state: leave it empty for the next file.
afterEach(() => herdr.setSpaces([]));

/** A pane with no window: its own cache, counts and busy table, as `init` makes them. */
function pane() {
  const view = new Tasks();
  view.cx = { notify() {}, timer: { after() {} } };
  view.cache = new RepoCache();
  view.shownKey = view.cache.key();
  view.state = view.cache.get();
  view.counts = new Map();
  view.busy = new Map();
  view.failure = null;
  view.actionError = null;
  return view;
}

const RUN = { id: "r1", repo: "/work/shop", base_branch: "main", integration_branch: "integration/r1" };
const board = (...ids) => ({ seq: 1, run: RUN, finished: false, tasks: ids.map((id) => ({ id, status: "queued", derived: { status: "to_do" } })) });

test("the pane's body: cached list, loading only where tasks exist, empty at once, neutral while unknown", () => {
  assert.equal(paneState({ cached: true, count: 0 }), "list", "a cached board is shown whatever the count says");
  assert.equal(paneState({ cached: true, count: null }), "list");
  assert.equal(paneState({ cached: false, count: 3 }), "loading", "tasks exist, board not read yet");
  assert.equal(paneState({ cached: false, count: 0 }), "empty", "known empty: no loading line, the empty state at once");
  assert.equal(paneState({ cached: false, count: null }), "neutral", "count not back yet: neither Loading nor Nothing here");
  assert.equal(paneState({ cached: false }), "neutral");
  assert.equal(paneState(), "neutral");
});

test("a pane switched to another repository shows that repository's last board at once", () => {
  herdr.setSpaces([{ folder: "/work/shop", active: true }]);
  const view = pane();
  view.sync();
  assert.equal(view.state, null, "nothing read for the shop yet");
  assert.equal(view.pane(), "neutral");
  view.counts.set("/work/shop", 2);
  assert.equal(view.pane(), "loading");

  view.cache.set("/work/shop", board("A", "B"));
  view.sync();
  assert.deepEqual(view.state.tasks.map((t) => t.id), ["A", "B"]);
  assert.equal(view.pane(), "list");

  // Switch to the blog: nothing cached, known empty → the empty state, not the shop's list.
  herdr.setSpaces([{ folder: "/work/blog", active: true }]);
  view.counts.set("/work/blog", 0);
  view.sync();
  assert.equal(view.state, null);
  assert.equal(view.pane(), "empty");
  view.cache.set("/work/blog", board("Z"));

  // Back to the shop: its cached board is there with no read at all.
  herdr.setSpaces([{ folder: "/work/shop", active: true }]);
  view.sync();
  assert.deepEqual(view.state.tasks.map((t) => t.id), ["A", "B"]);
  assert.equal(view.pane(), "list");
});

test("a read that finishes after a switch is kept for its own repository, not drawn in the shown one", () => {
  herdr.setSpaces([{ folder: "/work/blog", active: true }]);
  const view = pane();
  view.sync();
  view.cache.set("/work/shop", board("A"));
  view.sync();
  assert.equal(view.state, null, "the shop's late answer does not appear in the blog");
  herdr.setSpaces([{ folder: "/work/shop", active: true }]);
  view.sync();
  assert.equal(view.state.tasks.length, 1);
});

test("a pressed verb shows at once in the pane, a second press is ignored, and it is confirmed after the answer", async () => {
  herdr.SHARED.clear();
  herdr.setSpaces([{ folder: "/work/shop", active: true }]);
  const view = pane();
  const calls = [];
  let answer;
  view.client = {
    folder: "/work/shop",
    action: (body) => {
      calls.push(body);
      return new Promise((resolve) => (answer = resolve));
    },
  };
  view.refresh = async () => {};
  view.cache.set("/work/shop", board("T1"));
  view.sync();
  const task = view.state.tasks[0];
  const first = view.verb(task, "task.start");
  view.sync();
  assert.equal(view.state.tasks[0].derived.status, "working", "the row moved before the service answered");
  assert.equal(view.state.tasks[0].pending.label, "Starting…");
  await view.verb(task, "task.start");
  assert.equal(calls.length, 1, "a double press sends one verb");
  answer({});
  await first;
  assert.equal(view.actionError, null);
});

test("Pause sends run.pause, a paused board says Paused and Resume sends run.resume", async () => {
  herdr.SHARED.clear();
  herdr.setSpaces([{ folder: "/work/shop", active: true }]);
  const view = pane();
  const calls = [];
  view.client = { folder: "/work/shop", action: async (body) => void calls.push(body) };
  view.refresh = async () => {};
  view.cache.set("/work/shop", board("T1"));
  view.sync();
  await view.togglePause();
  assert.deepEqual(calls, [{ kind: "run.pause" }]);
  view.cache.set("/work/shop", { ...board("T1"), paused: true });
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
  record(true);
  try {
    const nodes = walk(view.render());
    assert.ok(nodes.some((n) => n.idv === "tasks-pause"), "the head draws the Pause/Resume button");
    const text = JSON.stringify(nodes);
    assert.match(text, /Paused/);
    assert.match(text, /Resume/);
  } finally {
    record(false);
  }
  await view.togglePause();
  assert.deepEqual(calls[1], { kind: "run.resume" });
  assert.equal(view.actionError, null);
  herdr.SHARED.clear();
});

test("a refused verb rolls the row back and says why in one line", async () => {
  herdr.SHARED.clear();
  herdr.setSpaces([{ folder: "/work/shop", active: true }]);
  const view = pane();
  view.client = { folder: "/work/shop", action: () => Promise.reject(new Error("nope")) };
  view.refresh = async () => {};
  view.cache.set("/work/shop", { seq: 1, tasks: [{ id: "T1", status: "working", derived: { status: "working" } }] });
  view.sync();
  await view.verb(view.state.tasks[0], "task.stop");
  view.sync();
  assert.equal(view.state.tasks[0].derived.status, "working", "back to the true state");
  assert.equal(view.state.tasks[0].pending, undefined);
  assert.match(view.actionError, /Stop T1: nope/);
  herdr.SHARED.clear();
});

test("the Tasks pane draws an old review-out task and its Needs you badge counts the open ask", () => {
  herdr.SHARED.clear();
  herdr.setSpaces([{ id: "spshop", folder: "/work/shop", active: true }]);
  const view = pane();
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
  const old = Date.now() - 20 * 60 * 60 * 1000;
  const mk = (id, word) => ({
    id,
    title: `task ${id}`,
    status: "queued",
    derived: { status: word },
    added_at_ms: old,
    touched_at_ms: old,
  });
  view.cache.set("/work/shop", {
    seq: 1,
    spaces: [{ id: "sp-shop", name: "shop", folder: "/work/shop" }],
    tasks: [mk("OUT", "needs_you"), mk("OLD", "queued")],
    asks: [{ id: "review-out-2", task: "OUT", kind: "question", text: "OUT: review failed", options: ["retry with another round", "take it as it is", "drop it"] }],
    needs: [{ seq: 1, task: "OUT", body: "OUT: review failed", default_action: "x", kind: "decision", actions: ["review", "drop"] }],
  });
  view.sync();
  record(true);
  let nodes;
  let root;
  try {
    root = view.render();
    nodes = walk(root);
    // The row of a task with an open ask offers Answer (the card's choices) and Drop.
    assert.ok(nodes.some((n) => n.idv === "task-OUT-answer"), "the asking row draws its Answer pill");
    assert.ok(nodes.some((n) => n.idv === "task-OUT-drop"), "the asking row draws its Drop pill");
    // A click on Answer runs the pane's own handler (no stub): it opens the task's
    // chat as a tab in the main pane and points the chat at the waiting card.
    herdr.RUNS.length = 0;
    click(root, "task-OUT-answer");
    assert.ok(herdr.RUNS.some((run) => run.name === "tab.new" && run.args?.name === "OUT"), "Answer opens the task's tab");
    assert.equal(herdr.shared("shprd.chat.focus")?.space, "OUT", "and scrolls to its card");
    herdr.setShared("tasks.thread", { task: "OUT", title: "", view: "chat", at: Date.now() });
    // The thread's chat follows what the pane shared and draws the card the open
    // ask makes, choices and all, through its own render (not `cardsOf` by hand).
    const board = view.cache.get("/work/shop");
    const chat = new Chat();
    chat.cx = { notify() {}, timer: { after() {} } };
    chat.thread = true;
    chat.client = { folder: "/work/shop", id: () => "abc", state: async () => board, asks: async () => ({ asks: board.asks }), call: async () => ({}) };
    chat.state = board;
    chat.asks = { asks: board.asks };
    chat.chat = emptyChat();
    chat.failure = null;
    chat.refusal = null;
    chat.sending = false;
    chat.watching = true;
    chat.opened = new Set();
    chat.scroll = ScrollHandle.new();
    chat.drawn = { rows: 0, cards: 0 };
    chat.pinned = null;
    chat.answering = null;
    chat.answerRefusal = null;
    chat.typing = null;
    chat.draft = null;
    chat.input = inputState({ placeholder: "Message the agent" });
    chat.space = chat.wanted();
    assert.equal(chat.space, "OUT", "the thread follows the task the pane opened");
    chat.render();
    const drawn = chat.shown ?? [];
    assert.ok(drawn.some((card) => card.task === "OUT"), "the thread shows the open ask's card");
    const opened = drawn.find((card) => card.task === "OUT");
    const drawnCard = walk(chat.card(herdr.theme(), { red: "#f00", amber: "#fa0", green: "#0f0" }, opened));
    const cardWords = drawnCard.flatMap((n) => n.kids.filter((kid) => typeof kid === "string")).join("\n");
    for (const choice of ["retry with another round", "take it as it is", "drop it"]) {
      assert.ok(cardWords.includes(choice), `the opened card offers "${choice}"`);
    }
  } finally {
    record(false);
  }
  const words = nodes.flatMap((node) => node.kids.filter((kid) => typeof kid === "string"));
  assert.ok(words.includes("Answer"), "the pill is labelled Answer");
  assert.ok(words.includes("1"), "the Needs you badge counts the asking task");
  assert.ok(words.some((w) => w.includes("task OUT")), "the asking task's row is drawn");
  assert.ok(!words.some((w) => w.includes("task OLD")), "the unasked old task stays folded away");
  herdr.SHARED.clear();
});

test("a run-wide row's click asks the shown space's coordinator chat for the row's own key (NEED: stripped)", () => {
  herdr.setSpaces([
    { id: "sp1", folder: "/work/shop", active: false, tabs: [{ id: "shprd-coordinator-sp1", name: "2", active: false }] },
    { id: "sp2", folder: "/work/api", active: true, tabs: [{ id: "tb-chat", name: "Assistant", active: true }, { id: "shprd-coordinator-sp2", name: "2", active: false }] },
  ]);
  herdr.RUNS.length = 0;
  const view = pane();
  view.open({ id: "NEED:self-update", synthetic: "run_wide", title: "The update did not finish" });
  assert.deepEqual(herdr.RUNS.filter((r) => r.name === "tab.select").map((r) => r.args.id), ["shprd-coordinator-sp2"]);
  const want = herdr.shared("shprd.chat.focus");
  assert.equal(want.space, "coordinator");
  assert.equal(want.key, "self-update", "the row's key, not `NEED:self-update`");
});

test("End run names the tasks it leaves and sends run.end with them on the person's confirm; Close run sends run.close", async () => {
  herdr.SHARED.clear();
  herdr.setSpaces([{ folder: "/work/shop", active: true }]);
  const view = pane();
  const calls = [];
  view.client = { folder: "/work/shop", action: async (body) => void calls.push(body) };
  view.refresh = async () => {};
  view.cache.set("/work/shop", {
    ...board("T1"),
    run_end: { can_close: false, leaves: [{ task: "T1", status: "working", branch: "shprd/r1/T1" }] },
  });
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
  record(true);
  try {
    let nodes = walk(view.render());
    assert.ok(!nodes.some((n) => n.idv === "tasks-close-run"), "Close run is not");
    assert.deepEqual(tasksMenu({ menu: "group", items: [], group: false, end: true }).map((r) => r.label ?? r.heading), ["Run", "End run…"], "End run is in the ⋯ menu");
    herdr.setShared("tasks.choice", { menu: "run", key: "end", at: Date.now() });
    view.takeChoice();
    nodes = walk(view.render());
    assert.match(JSON.stringify(nodes), /T1, working/, "the confirm names what it leaves");
    assert.deepEqual(calls, [], "nothing is sent before the confirm");
  } finally {
    record(false);
  }
  await view.submitEndRun();
  assert.deepEqual(calls, [{ kind: "run.end", tasks: ["T1"] }]);
  assert.equal(view.endingRun, null);

  view.cache.set("/work/shop", {
    ...board("T1"),
    run_end: { can_close: true, close_note: "every task landed straight into main", leaves: [] },
  });
  view.sync();
  record(true);
  try {
    const nodes = walk(view.render());
    assert.ok(nodes.some((n) => n.idv === "tasks-close-run"), "Close run is offered once everything landed");
    assert.ok(!nodes.some((n) => n.idv === "tasks-end-run"));
  } finally {
    record(false);
  }
  view.beginEndRun("close");
  await view.submitEndRun();
  assert.deepEqual(calls[1], { kind: "run.close" });
  herdr.SHARED.clear();
});
