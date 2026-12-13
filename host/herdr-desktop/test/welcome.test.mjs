// SHP-13: closing the Orchestrator tab never orphans the coordinator. The centre
// shows an empty screen (never another agent), a visible control reopens the
// coordinator, the chat never falls back to another product's agent, and the
// coordinator's waiting question is a card in the Tasks pane with the tab closed.
//
//   node --import ./test/boot.mjs --test test/

import test, { afterEach } from "node:test";
import assert from "node:assert/strict";

import * as herdr from "herdr";
import { record, walk } from "gpui-kit";
import Welcome, { freshCoordinator } from "../mods/shprd-welcome/main.js";
import Tasks from "../mods/shprd-tasks/main.js";
import { Client, RepoCache } from "../mods/lib/client.js";
import { WELCOME_KEY, WELCOME_WORDS, welcomeRows, welcomeWanted } from "../mods/lib/welcome.js";
import { seenWith, strayTab } from "../mods/lib/tabstrip.js";
import { coordinatorQuestionRow, listView } from "../mods/lib/board.js";
import { WORDS, coordinatorDown } from "../mods/lib/chat.js";
import { NEW_WORDS, newMenu } from "../mods/lib/menu.js";

afterEach(() => {
  herdr.reset();
  herdr.setSpaces([]);
});

const SERVED = [{ herdr_id: "sp", folder: "/work/shop" }];
const ASSISTANT = { tab: "assist", mod: "chat" };
const space = (tabs) => ({ id: "sp", folder: "/work/shop", name: "shop", tabs });

test("closed coordinator tab: the empty screen is wanted, with nothing of shprd's on show", () => {
  const closed = space([{ id: "assist", name: "Assistant", active: true }]);
  assert.equal(welcomeWanted(closed, [ASSISTANT], SERVED), "sp", "another product's Assistant is never what the centre shows");
  assert.equal(welcomeWanted(space([]), [], SERVED), "sp", "no tab at all is the empty screen, never a blank area");
  // The coordinator's tab is open: no screen.
  const open = space([{ id: "shprd-coordinator-sp", name: "Orchestrator", active: true }]);
  assert.equal(welcomeWanted(open, [{ tab: "shprd-coordinator-sp", mod: "shprd-chat" }], SERVED), null);
  // A task's tab keeps the centre; a space the service does not serve is not shprd's.
  const task = space([{ id: "t1", name: "SHP-1", active: true }]);
  assert.equal(welcomeWanted(task, [], SERVED), null);
  assert.equal(welcomeWanted(closed, [ASSISTANT], []), null);
});

test("with the tab closed the centre moves to the person's own tab, never to the Assistant, and Shepherdr is told not to add one", () => {
  const tabs = [{ id: "assist", name: "Assistant", active: true }, { id: "sh", name: "shell" }];
  const closed = space(tabs);
  assert.equal(strayTab(closed, [ASSISTANT], { served: true }), "sh");
  assert.equal(strayTab(space([tabs[0]]), [ASSISTANT], { served: true }), null, "nothing of the person's: the empty screen shows");
  assert.equal(strayTab(closed, [ASSISTANT]), null, "an unserved space is left exactly as it is");
  // A served space with its coordinator tab closed is still noted in Shepherdr's seen list.
  const list = [{ id: "sp", name: "shop", tabs: [{ id: "assist" }] }];
  assert.deepEqual(seenWith([], list, SERVED), ["sp"]);
  assert.equal(seenWith([], list, []), null);
});

test("the screen's four buttons carry the live keys, and the keys exist", () => {
  const keys = [
    { section: "layout:shprd", keys: "ctrl-shift-o", action: "shprd-tabs.open-coordinator" },
    { section: "layout:shprd", keys: "ctrl-shift-n", action: "shprd-tabs.new-task" },
    { section: "layout:shprd", keys: "ctrl-shift-e", action: "shprd-tabs.new-space" },
  ];
  const rows = welcomeRows(keys, { mac: false });
  assert.deepEqual(rows.map((row) => [row.label, row.keys]), [
    ["Open coordinator chat", "Ctrl+Shift+O"],
    ["Start a new coordinator", ""],
    ["New task", "Ctrl+Shift+N"],
    ["Add a folder", "Ctrl+Shift+E"],
  ]);
  assert.equal(welcomeRows(keys, { mac: true })[0].keys, "⌃⇧O");
  assert.equal(welcomeRows([])[0].keys, "", "an unbound action says no key");
});

test("the Welcome mod draws the logo, the words and three buttons only when the bar asks", () => {
  herdr.reset();
  const view = new Welcome();
  view.cx = { notify() {}, spawn() {} };
  record(true);
  let hidden;
  let shown;
  try {
    hidden = view.render(view.cx);
    herdr.setShared(WELCOME_KEY, { space: "sp" });
    shown = view.render(view.cx);
  } finally {
    record(false);
  }
  assert.equal(walk(hidden).length, 1, "nothing is drawn while the coordinator's tab is open");
  const nodes = walk(shown);
  assert.ok(nodes.some((node) => String(node.src ?? "").endsWith("shprd-mark.svg")), "the shprd logo");
  const ids = nodes.map((node) => node.idv).filter(Boolean);
  for (const id of ["welcome-coordinator", "welcome-task", "welcome-folder"]) assert.ok(ids.includes(id), id);
  const text = nodes.flatMap((node) => node.kids.filter((kid) => typeof kid === "string"));
  for (const word of [WELCOME_WORDS.title, "Open coordinator chat", "New task", "Add a folder"]) {
    assert.ok(text.includes(word), `the screen says ${word}`);
  }
});

test("Open coordinator chat asks the service to reattach or start the coordinator", async () => {
  const calls = [];
  const client = new Client({ base: "http://x", dir: "/d", record: { id: "1" }, token: "t" }, {
    fetch: async (url, init) => {
      calls.push([init?.method, String(url)]);
      return { ok: true, status: 204, text: async () => "", json: async () => ({}) };
    },
  });
  await client.openCoordinator().catch(() => {});
  assert.deepEqual(calls[0], ["POST", "http://x/api/coordinator/open"]);
});

test("the + menu has a visible Open coordinator chat row", () => {
  const rows = newMenu({ roster: null });
  const row = rows.find((entry) => entry.id === "open-coordinator");
  assert.equal(row.label, NEW_WORDS.openCoordinator);
});

test("the chat says so and offers to open one when there is no coordinator, never another agent", () => {
  assert.equal(coordinatorDown("coordinator", { live_agents: [] }), WORDS.coordinatorDown);
  assert.match(WORDS.coordinatorDown, /Open it or start it/);
  assert.match(WORDS.coordinatorDown, /nothing is sent to any other assistant/);
  // Another product's Assistant is not shprd's agent: only shprd's own coordinator counts.
  assert.equal(
    coordinatorDown("coordinator", { live_agents: [{ role: "coordinator", ended_ms: 5 }] }),
    WORDS.coordinatorDown,
  );
  assert.equal(coordinatorDown("coordinator", { live_agents: [{ role: "coordinator" }] }), null);
});

const QUESTION = { id: "toolu_q", question: "Round the results?", answerable: true, options: [{ label: "Yes" }, { label: "No" }] };

test("a coordinator question is a For you row with its tab closed, answerable in place", async () => {
  const row = coordinatorQuestionRow(QUESTION);
  assert.equal(row.synthetic, "coordinator_question");
  assert.deepEqual(row.question.options.map((option) => [option.label, option.answer]), [["Yes", 1], ["No", 2]]);
  assert.equal(coordinatorQuestionRow(null), null);
  const view = listView({ tasks: [] }, { coordinatorQuestion: QUESTION });
  const you = view.groups.find((group) => group.key === "you");
  assert.equal(you.tasks[0].id, "QUESTION:toolu_q");
  assert.equal(listView({ tasks: [] }, {}).groups.length, 0, "no question, no row");

  // Pressing a choice posts the answer to the coordinator's chat, tab open or not.
  const pane = new Tasks();
  pane.cx = { notify() {} };
  pane.cache = new RepoCache();
  pane.busy = new Map();
  pane.question = QUESTION;
  const answers = [];
  pane.client = { answerQuestion: async (space, id, how) => answers.push({ space, id, how }) };
  pane.refresh = async () => {};
  await pane.answerQuestion(row.question, 2);
  assert.deepEqual(answers, [{ space: "coordinator", id: "toolu_q", how: { option: 2 } }]);
  assert.equal(pane.question, null, "the card goes");
});

test("the pane reads the question only while a coordinator runs", async () => {
  const pane = new Tasks();
  pane.cache = new RepoCache();
  pane.state = { live_agents: [{ role: "coordinator" }] };
  pane.client = { coordinatorQuestion: async () => QUESTION };
  await pane.readQuestion();
  assert.equal(pane.question.id, "toolu_q");
  pane.state = { live_agents: [] };
  await pane.readQuestion();
  assert.equal(pane.question, null);
});

test("clicking the question with no coordinator tab asks the service to bring it back", () => {
  herdr.reset();
  herdr.setSpaces([{ id: "sp", active: true, tabs: [{ id: "sh", name: "shell", active: true }] }]);
  const pane = new Tasks();
  pane.cx = { notify() {}, open_url() {} };
  let opened = 0;
  pane.client = { openCoordinator: async () => { opened += 1; } };
  pane.open(coordinatorQuestionRow(QUESTION));
  assert.equal(opened, 1);
});

test("Start a new coordinator asks first, then restarts and opens the chat; a refusal is said", async () => {
  herdr.reset();
  herdr.setShared(WELCOME_KEY, { space: "sp" });
  const view = new Welcome();
  let spawned = null;
  view.cx = { notify() {}, spawn(fn) { spawned = fn(); }, sleep: async () => {} };
  view.confirming = false;
  const calls = [];
  const client = {
    restartCoordinator: async () => calls.push("restart"),
    openCoordinator: async () => calls.push("open"),
  };
  const text = () =>
    walk(view.render(view.cx)).flatMap((node) => node.kids.filter((kid) => typeof kid === "string"));
  record(true);
  try {
    assert.ok(text().includes("Start a new coordinator"), "offered beside Open coordinator chat");
    assert.ok(text().includes("Open coordinator chat"));
    assert.equal(text().includes(WELCOME_WORDS.freshWarn), false, "nothing is said until it is pressed");
    view.press("fresh");
    assert.deepEqual(calls, [], "pressing alone acts on nothing");
    assert.ok(text().includes(WELCOME_WORDS.freshWarn));
    assert.match(WELCOME_WORDS.freshWarn, /ends the current coordinator's chat/);
    assert.match(WELCOME_WORDS.freshWarn, /tasks and the log are kept/);
    // Keep it: nothing happens.
    view.confirming = false;
    assert.equal(text().includes(WELCOME_WORDS.freshWarn), false);
  } finally {
    record(false);
  }
  // The confirmed action: restart (ends every coordinator, starts one), then open its chat.
  await freshCoordinator(client);
  assert.deepEqual(calls, ["restart", "open"]);
  // With no service running a confirm click says so and leaves nothing half-done.
  view.client = null;
  view.confirming = true;
  view.startNew();
  assert.equal(view.confirming, false, "the confirm is spent");
  await spawned;
  assert.equal(view.busy, false);
});

// SHP-28: closing the Orchestrator tab of a space whose only tab it is closed the whole
// space (the window drops a space with its last tab). Every close a person can reach now
// opens a keeper tab first, so the space stays and the empty screen shows.
import { closeTab, needsKeeper } from "../mods/lib/panel.js";

test("closing a space's only tab, the coordinator's, opens a keeper first and then closes it", () => {
  const only = space([{ id: "shprd-coordinator-sp", name: "Orchestrator", active: true }]);
  herdr.setSpaces([only]);
  closeTab("shprd-coordinator-sp");
  assert.equal(herdr.RUNS.length, 2);
  assert.equal(herdr.RUNS[0].name, "tab.new");
  assert.deepEqual({ ...herdr.RUNS[0].args, props: undefined }, { space: "sp", name: "shprd", mod: "shprd-welcome", focus: true, props: undefined });
  assert.deepEqual(herdr.RUNS[1], { name: "tab.close", args: { id: "shprd-coordinator-sp" } });
});

test("a close with the shown tab (Ctrl+Shift+W) does the same, and another tab or space is closed plainly", () => {
  herdr.setSpaces([space([{ id: "shprd-coordinator-sp", name: "Orchestrator", active: true }])]);
  closeTab();
  assert.equal(herdr.RUNS[0].name, "tab.new");
  herdr.reset();
  const two = space([{ id: "shprd-coordinator-sp", name: "Orchestrator", active: true }, { id: "sh", name: "shell" }]);
  herdr.setSpaces([two]);
  closeTab("shprd-coordinator-sp");
  assert.deepEqual(herdr.RUNS, [{ name: "tab.close", args: { id: "shprd-coordinator-sp" } }], "other tabs: no keeper");
  assert.equal(needsKeeper(space([{ id: "sh", name: "shell" }]), "sh"), false, "a person's own sole tab is not the coordinator's");
});

test("the keeper tab has no pill and leaves the centre to the empty screen", () => {
  const keeper = { tab: "keep", mod: "shprd-welcome" };
  const closed = space([{ id: "keep", name: "shprd", active: true }]);
  assert.equal(welcomeWanted(closed, [keeper], SERVED), "sp");
  assert.equal(strayTab(closed, [keeper], { served: true }), null);
});
