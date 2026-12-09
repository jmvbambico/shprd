// Unit tests for the tab bar's menus: the rows the "+" menu, a tab's menu, the
// app's menu and a pane's menu offer, in the order and the words they are drawn.
//
//   node --import ./test/boot.mjs --test test/          (node 22+)
//   bun test --preload ./test/bun-boot.mjs test/        (bun)
//
// The rows are pure data, so nothing here needs Herdr or a service: the roster is
// a real `GET /api/roster` (`test/fixtures/roster.json`) and the tabs are a real
// window's (`test/fixtures/spaces.json`), and the assertions are the words a
// person reads.

import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import {
  MENU,
  NEW_WORDS,
  NOT_INSTALLED_SHOWN,
  agentChoices,
  agentHint,
  appMenu,
  firstPickable,
  isCoordinator,
  reservedTabName,
  menuHeight,
  newMenu,
  paneMenu,
  pickable,
  renamable,
  restartable,
  stepPick,
  switchAgentMenu,
  tabMenu,
} from "../mods/lib/menu.js";

/** The roster a real service answered. */
const ROSTER = JSON.parse(
  readFileSync(new URL("./fixtures/roster.json", import.meta.url), "utf8"),
);

/** One space's tabs, from a real window's list. */
const SPACES = JSON.parse(
  readFileSync(new URL("./fixtures/spaces.json", import.meta.url), "utf8"),
).spaces;

/** The space whose tabs hold a worker and a reviewer. */
const SPACE = SPACES.find((space) => space.tabs.some((tab) => tab.name.endsWith("·review")));

/** The roster with `missing` program names not installed, in its own order. */
function rosterWithout(...missing) {
  return {
    programs: ROSTER.programs.map((program) => ({
      ...program,
      installed: !missing.includes(program.id),
    })),
  };
}

/** The rows' labels, in order, with headings marked. */
const words = (rows) =>
  rows.map((row) => (row.sep ? "—" : row.heading ? `# ${row.heading}` : row.label));

test("the + menu offers Terminal, New space, New task, then the roster", () => {
  const rows = newMenu({ roster: ROSTER });
  assert.deepEqual(words(rows), [
    NEW_WORDS.terminal,
    NEW_WORDS.newSpace,
    NEW_WORDS.newTask,
    NEW_WORDS.openCoordinator,
    `# ${NEW_WORDS.agents}`,
    "Claude Code",
    "Codex",
    "Kilo",
    "OpenCode",
    "Pi",
  ]);
  // The installed ones are numbered 1–9, which is the key that starts them.
  assert.deepEqual(
    rows.filter((row) => row.action === "agent").map((row) => row.hint),
    ["1", "2", "3", "4", "5"],
  );
  // The fixed rows carry what they run; the terminal's space is the caller's.
  assert.deepEqual(rows[0].command, { name: "tab.new", args: {} });
  assert.equal(rows[1].id, "new-space");
  assert.equal(rows[2].id, "new-task");
  assert.equal(rows[3].id, "open-coordinator", "the way back to a coordinator whose tab was closed");
  assert.equal(rows[3].label, "Open coordinator chat");
  assert.equal(rows[1].command, undefined, "New space… is this window's dialog, not a command");
  assert.equal(rows[2].command, undefined, "New task… is this window's, not a command");
});

test("a program this machine lacks is offered dimmed and says so", () => {
  const rows = newMenu({ roster: rosterWithout("codex") });
  const codex = rows.find((row) => row.id === "agent:codex");
  assert.equal(codex.disabled, true);
  assert.equal(codex.hint, NEW_WORDS.notInstalled);
  // The installed ones keep counting from one, so a key never starts the wrong
  // program: the missing one is not numbered.
  const pi = rows.find((row) => row.id === "agent:pi");
  assert.equal(pi.hint, "4");
  assert.equal(pi.disabled, false);
});

test("at most two programs that are not installed are offered, after the rest", () => {
  const roster = rosterWithout("claude", "codex", "kilo");
  const choices = agentChoices(roster.programs);
  assert.deepEqual(
    choices.map((program) => program.id),
    ["opencode", "pi", "claude", "codex"],
    "the installed ones first, then the first two missing",
  );
  assert.equal(choices.filter((program) => !program.installed).length, NOT_INSTALLED_SHOWN);
  // The installed ones get the keys, whatever their place in the table.
  assert.equal(agentHint(choices[0], 0), "1");
  assert.equal(agentHint(choices[2], 2), NEW_WORDS.notInstalled);
});

test("the roster's absence or failure is a line, not an empty menu", () => {
  const loading = newMenu({ loading: true }).at(-1);
  assert.equal(loading.note, NEW_WORDS.loading);
  // A copy that has not been told either way says nothing rather than a guess.
  assert.equal(newMenu({}).at(-1).note, "");
  const failed = newMenu({ failure: "shprd serve is not running" }).at(-1);
  assert.equal(failed.note, "shprd serve is not running");
  const empty = newMenu({ roster: { programs: [] } }).at(-1);
  assert.equal(empty.note, NEW_WORDS.failed);
});

test("a tab's menu is Rename, Restart when it can, then Close tab", () => {
  const tab = SPACE.tabs.at(-1);
  const plain = tabMenu({ id: tab.id, restartable: false });
  assert.deepEqual(words(plain), ["Rename…", "—", "Close tab"]);
  assert.deepEqual(plain.at(-1).command, { name: "tab.close", args: { id: tab.id } });
  const restarted = tabMenu({ id: tab.id, restartable: true });
  assert.deepEqual(words(restarted), ["Rename…", "Restart", "—", "Close tab"]);
  const restart = restarted.find((row) => row.id === "restart");
  assert.equal(restart.action, "restart", "Restart is the service's retry, not a command");
  assert.equal(restart.command, undefined);
});

test("only a tab shprd titled, with an agent in it, can be restarted", () => {
  const worker = SPACE.tabs[0];
  const panes = [{ tab: worker.id, program: { agent: true } }];
  assert.equal(restartable(worker, panes), true);
  // A person's own tab has no attempt to retry.
  assert.equal(restartable({ id: "tb1", name: "zsh" }, panes), false);
  // A shprd-titled tab with nothing reporting as an agent has nothing to restart.
  assert.equal(
    restartable({ id: "tb1", name: "claude·T1" }, [{ tab: "tb1", program: { agent: false } }]),
    false,
  );
});

test("the app's menu is New space…, New task… and Keybinds, with no theme rows", () => {
  assert.deepEqual(words(appMenu()), ["New space…", "New task…", "—", "Keybinds"]);
  assert.equal(
    appMenu().some((row) => String(row.label).startsWith("Theme")),
    false,
    "the theme is Herdr's own setting, not a row here",
  );
});

test("a pane's menu splits, zooms, closes, and sends back only a kept sub-agent", () => {
  const plain = paneMenu({ pane: "p12" });
  assert.deepEqual(words(plain), ["Split right", "Split down", "Zoom", "Close pane"]);
  assert.deepEqual(plain[0].command, {
    name: "pane.split",
    args: { direction: "right", pane: "p12" },
  });
  assert.deepEqual(plain[1].command, {
    name: "pane.split",
    args: { direction: "down", pane: "p12" },
  });
  assert.deepEqual(plain.at(-1).command, { name: "pane.close", args: { pane: "p12" } });

  const kept = paneMenu({
    pane: "p12",
    sendBack: { name: "assistant", terminal: "t7" },
  });
  assert.deepEqual(words(kept).slice(3, 4), ["Send back to assistant"]);
  assert.deepEqual(kept[3].command, { name: "terminal.park", args: { terminal: "t7" } });

  // A terminal shown outside a tab has no pane: there is no menu to open.
  assert.deepEqual(paneMenu({ pane: null }), []);
});

test("a menu's height is its rows' own, so a popup is never taller than its content", () => {
  // Three rows and a separator: the padding, twice, then the rows, then padding.
  const rows = appMenu();
  assert.equal(
    menuHeight(rows),
    MENU.pad * 2 + MENU.row * 3 + MENU.sep + 1,
  );
  const plus = newMenu({ roster: ROSTER });
  assert.equal(
    menuHeight(plus),
    MENU.pad * 2 + MENU.row * 9 + MENU.heading + 1,
    "four fixed rows, a heading and five programs",
  );
  assert.equal(menuHeight([]), MENU.pad * 2 + 1);
});

test("↑ and ↓ step over headings, notes, separators and dimmed rows, and wrap", () => {
  const rows = newMenu({ roster: rosterWithout("opencode", "kilo", "pi") });
  const picks = rows.map((row, i) => (pickable(row) ? i : null)).filter((i) => i !== null);
  assert.ok(picks.every((i) => !rows[i].heading && !rows[i].note && !rows[i].disabled));
  // Terminal, New space, New task, Open coordinator chat: the heading after them is skipped.
  assert.equal(firstPickable(rows), 0);
  assert.equal(stepPick(rows, 3, 1), 5, "down from the last fixed row lands past the heading");
  assert.equal(stepPick(rows, 5, -1), 3, "up from the first program lands past the heading");
  // At the last pickable row down wraps to the first; at the first up wraps to the last.
  assert.equal(stepPick(rows, picks.at(-1), 1), picks[0]);
  assert.equal(stepPick(rows, picks[0], -1), picks.at(-1));
  // A dimmed (not installed) row is never landed on.
  const dim = rows.findIndex((row) => row.disabled);
  assert.ok(dim > 0 && !picks.includes(dim));
  // A menu with nothing to pick keeps its place instead of looping.
  assert.equal(stepPick([{ heading: "x" }, { note: "y" }], 0, 1), 0);
  assert.equal(firstPickable([{ heading: "x" }, { id: "a", label: "A" }]), 1);
});

test("the coordinator's tab menu adds Edit instructions… and Switch agent, and no Rename", () => {
  // Keyed on the tab's id: the service titles the tab with the role's name.
  assert.equal(isCoordinator({ id: "w1/shprd-coordinator-abc", name: "Orchestrator" }), true);
  assert.equal(isCoordinator({ id: "tb9", name: "coordinator" }), false);
  assert.equal(isCoordinator({ name: "claude·T1" }), false);
  assert.equal(reservedTabName("Coordinator"), true);
  assert.equal(reservedTabName("SHP-12"), true);
  assert.equal(reservedTabName("claude·SHP-12"), true);
  assert.equal(reservedTabName("scratch"), false);
  const rows = tabMenu({ id: "tb1", coordinator: true, renamable: renamable({ id: "w1/shprd-coordinator-abc" }) });
  assert.deepEqual(words(rows), ["Edit instructions…", "Switch agent", "—", "Close tab"]);
  assert.equal(rows.find((row) => row.id === "switch-agent").hint, "›");
  // A person's own tab keeps Rename and has neither coordinator row.
  assert.deepEqual(words(tabMenu({ id: "tb2" })), ["Rename…", "—", "Close tab"]);
});

test("a tab shprd titled is not renamed, so shprd can still find it", () => {
  assert.equal(renamable({ name: "claude·T1" }), false);
  assert.equal(renamable({ name: "claude·T1·review" }), false);
  assert.equal(renamable({ id: "x/shprd-coordinator-1", name: "Orchestrator" }), false);
  assert.equal(renamable({ name: "zsh" }), true);
  assert.equal(renamable({ name: "1" }), true);
});

test("Switch agent lists the installed programs with Back first and the current one marked", () => {
  const roster = rosterWithout("pi");
  const rows = switchAgentMenu({ roster, current: "claude" });
  assert.equal(rows[0].id, "back");
  assert.deepEqual(words(rows).slice(0, 2), ["Back", "# Switch agent"]);
  const programs = rows.filter((row) => row.action === "switch");
  assert.ok(programs.length > 0 && programs.every((row) => row.program !== "pi"));
  assert.equal(programs.find((row) => row.program === "claude").hint, "Current");
  // The pointer starts on Back and ↓ lands on the first program, past the heading.
  assert.equal(stepPick(rows, 0, 1), 2);
  // Before the roster is read, and when it failed, a dim line says so.
  assert.equal(switchAgentMenu({ loading: true }).at(-1).note, NEW_WORDS.loading);
  assert.equal(switchAgentMenu({ roster: null }).at(-1).note, NEW_WORDS.failed);
});

test("D33/D34: Restart keeps the menu up until the service answers; a pick is the row that was drawn", async () => {
  const herdr = await import("herdr");
  const { default: Menu } = await import("../mods/shprd-menu/main.js");
  herdr.reset();
  herdr.setProps({ overlay: "ov-menu", tab: "tab", target: { id: "tb1" } });
  herdr.setSpaces([{ id: "sp1", active: true, tabs: [{ id: "tb1", name: "claude·T1", active: true }] }]);
  herdr.setPanes([{ tab: "tb1", program: { agent: "claude" } }]);
  const cx = {
    sleep: () => new Promise(() => {}),
    notify: () => {},
    focus_handle: () => ({ focus: () => {} }),
    timer: { after: () => ({ cancel: () => {} }), every: () => ({ cancel: () => {} }) },
  };
  const menu = new Menu();
  menu.init({}, cx);
  const retried = [];
  menu.restart = async (task) => retried.push(task);
  menu.render();
  const at = menu.drawn.findIndex((row) => row.id === "restart");
  assert.ok(at >= 0, "an agent's tab offers Restart");
  // The live rows change after the menu was drawn (the agent stopped reporting, so
  // Restart drops out and every row below it moves up): the pick is still the
  // row the person saw, not whatever now sits at that index.
  herdr.setPanes([]);
  assert.notEqual(menu.rows()[at]?.id, "restart");
  menu.choose(at);
  assert.deepEqual(retried, ["T1"]);
  assert.deepEqual(herdr.CLOSED, [], "the popup stays up, so a refusal under the rows can be read");
});

// -- SHP-148: ND11 ND12 ND13 -------------------------------------------------------

import { coordinatorSwitch } from "../mods/lib/settings.js";
import { tabMenuHeight } from "../mods/lib/menu.js";

const coordRows = (source, extra = []) => ({
  values: [
    { key: "roles.coordinator.agent", value: "claude", source },
    { key: "roles.coordinator.model", value: "opus", source },
    ...extra,
  ],
});

test("ND11: Switch agent writes to the layer that answers, never an instruction for a missing control", () => {
  // Model set under "Everywhere": the menu writes there instead of answering `blocked`.
  const everywhere = coordinatorSwitch(coordRows("you"), "pi");
  assert.equal(everywhere.blocked, null);
  assert.equal(everywhere.forRepo, false);
  assert.ok(everywhere.writes.some((w) => w.key === "roles.coordinator.agent" && w.value === "pi"));
  // Set in the repo's own entry: written there.
  const repo = coordinatorSwitch(coordRows("repo_entry"), "pi");
  assert.equal(repo.forRepo, true);
  assert.equal(repo.blocked, null);
});

test("ND11: settings that could not be read write nothing", () => {
  const plan = coordinatorSwitch(null, "pi");
  assert.equal(plan.unread, true);
  assert.deepEqual(plan.writes, []);
});

test("ND12: a menu that can draw a line, and the Switch-agent view, are opened tall enough for them", () => {
  const plain = tabMenu({ id: "t", restartable: false, coordinator: false, renamable: true });
  assert.equal(tabMenuHeight(plain, {}), menuHeight(plain), "a plain tab menu has no line");
  const agent = tabMenu({ id: "t", restartable: true, coordinator: false, renamable: true });
  assert.ok(tabMenuHeight(agent, { restartable: true }) >= menuHeight(agent) + MENU.status, "room for a refused Restart");
  const coordinator = tabMenu({ id: "t", restartable: false, coordinator: true, renamable: false });
  const switching = switchAgentMenu({ roster: rosterWithout(), current: "claude" });
  assert.ok(tabMenuHeight(coordinator, { coordinator: true }) >= menuHeight(coordinator) + MENU.status);
  assert.ok(
    tabMenuHeight(coordinator, { coordinator: true }) >= menuHeight(switching.slice(0, 2 + MENU.programs), { status: true }),
    "the Switch-agent list fits",
  );
});

test("ND13: a start or a switch already on its way is not sent again", async () => {
  const herdr = await import("herdr");
  herdr.reset();
  const cx = {
    sleep: () => new Promise(() => {}),
    notify: () => {},
    focus_handle: () => ({ focus: () => {} }),
    timer: { after: () => ({ cancel: () => {} }), every: () => ({ cancel: () => {} }) },
  };
  const { default: NewMenu } = await import("../mods/shprd-new-menu/main.js");
  const added = new NewMenu();
  added.init({}, cx);
  added.starting = "claude";
  await added.start("pi");
  assert.equal(added.failure ?? null, null, "the second press went nowhere");
  assert.equal(added.starting, "claude");
  herdr.setProps({ overlay: "ov-menu", tab: "tab", target: { id: "tb1" } });
  const { default: Menu } = await import("../mods/shprd-menu/main.js");
  const menu = new Menu();
  menu.init({}, cx);
  menu.busy = true;
  await menu.switchTo("pi");
  await menu.restart("T1");
  assert.equal(menu.failure ?? null, null);
});

test("a Switch-agent list longer than the guess still fits the popup", () => {
  const rows = tabMenu({ id: "t1", restartable: false, coordinator: true, renamable: false });
  const guess = tabMenuHeight(rows, { coordinator: true });
  const big = tabMenuHeight(rows, { coordinator: true, installed: 11 });
  assert.ok(big >= guess + 5 * MENU.row, "five more programs add five rows");
});

// -- SHP-204: MD15 D31 -------------------------------------------------------------

import { planRoleWrites, sendWrites } from "../mods/lib/settings.js";

const mixed = (agentSource, modelSource, yours) => ({
  values: [
    { key: "roles.coordinator.agent", value: "claude", source: agentSource },
    { key: "roles.coordinator.model", value: "opus", source: modelSource, ...(yours ? { yours } : {}) },
  ],
});

test("MD15: agent under Everywhere and model under This repo: the switch clears the repo's model too", () => {
  const plan = coordinatorSwitch(mixed("you", "repo_entry"), "pi");
  assert.equal(plan.blocked, null);
  const clear = plan.writes.find((w) => w.key === "roles.coordinator.model");
  assert.ok(clear, "the model is cleared");
  assert.equal(clear.value, null);
  assert.equal(clear.repo, true, "in the repo's layer, where it lives");
  const agent = plan.writes.find((w) => w.key === "roles.coordinator.agent");
  assert.equal(agent.value, "pi");
  assert.equal(agent.repo, false);
  assert.ok(plan.writes.indexOf(clear) < plan.writes.indexOf(agent), "cleared before the program changes");
});

test("MD15: agent under This repo and model under Everywhere: the Everywhere model is kept", () => {
  const plan = coordinatorSwitch(mixed("repo_entry", "you"), "pi");
  assert.equal(plan.blocked, null);
  assert.ok(!plan.writes.some((w) => w.repo === false), "nothing is written to Everywhere");
  assert.equal(plan.writes.find((w) => w.key === "roles.coordinator.agent").repo, true);
  // The person's own value under a repo's one is kept as well.
  const stacked = planRoleWrites(mixed("repo_entry", "repo_entry", "sonnet"), "coordinator",
    { agent: "claude", model: "opus" }, { agent: "pi" }, "repo");
  assert.deepEqual(stacked.writes.filter((w) => w.key.endsWith(".model")).map((w) => [w.repo, w.value, w.prior]),
    [[true, null, "opus"]]);
});

test("MD15: a switch sends each write to its own layer and puts each back in its own", async () => {
  const doc = mixed("you", "repo_entry");
  const plan = coordinatorSwitch(doc, "pi");
  const calls = [];
  const put = async (key, value, repo) => {
    calls.push([key, value, repo]);
    if (key.endsWith(".agent") && value === "pi") throw Object.assign(new Error("no"), { code: "refused" });
  };
  const sent = await sendWrites(put, doc, plan.writes, plan.forRepo);
  assert.ok(sent.error);
  assert.deepEqual(calls.at(-1), ["roles.coordinator.model", "opus", true], "the repo's model goes back to the repo");
});

// -- SHP-236: the tab menu, the chat button and Settings send ONE write -----------

import { foldRepoSwitch, foldUndo } from "../mods/lib/settings.js";

/** codex with its own model, both in this repository's entry. */
const ON_CODEX = {
  values: [
    { key: "roles.coordinator.agent", value: "codex", source: "repo_entry" },
    { key: "roles.coordinator.model", value: "gpt-5.1-codex", source: "repo_entry" },
  ],
};

/** A client that records every `putSetting` and is the one `attach` keeps. */
function fakeClient(dir, refuse) {
  const calls = [];
  return {
    calls,
    serviceDir: dir,
    folder: null,
    id: () => "svc",
    settings: async () => ON_CODEX,
    roster: async () => ROSTER,
    putSetting: async (key, value, forRepo = null, also = null) => {
      calls.push({ key, value, forRepo, also });
      if (refuse?.(key, value, also)) throw Object.assign(new Error("refused"), { code: "refused" });
      return {};
    },
  };
}

test("SHP-236 H1: Menu.switchTo sends the program and its values as one write, and undoes as one", async () => {
  const herdr = await import("herdr");
  herdr.reset();
  const dir = "/shp236";
  try {
    herdr.putFile(`${dir}/service.json`, JSON.stringify({ port: 1, id: "svc" }));
    herdr.setProps({ overlay: "ov-menu", tab: "tab", target: { id: "tb1" } });
    const { default: Menu } = await import("../mods/shprd-menu/main.js");
    const cx = { sleep: async () => {}, notify: () => {}, focus_handle: () => ({ focus: () => {} }), timer: { after: () => ({ cancel: () => {} }), every: () => ({ cancel: () => {} }) } };
    // The same switch planned for the other two callers.
    const planned = foldRepoSwitch(coordinatorSwitch(ON_CODEX, "claude", ROSTER).writes);
    assert.equal(planned.length, 1, "one folded write");
    assert.ok(planned[0].also.length >= 1);

    const menu = new Menu();
    menu.init({}, cx);
    menu.roster = ROSTER;
    menu.client = fakeClient(dir);
    await menu.switchTo("claude");
    assert.equal(menu.failure ?? null, null);
    const calls = menu.client.calls;
    assert.equal(calls.length, 1, "one request");
    assert.equal(calls[0].key, planned[0].key);
    assert.deepEqual(calls[0].also.map((w) => w.key), planned[0].also.map((w) => w.key), "the values travel with the program");
    assert.equal(calls[0].forRepo, true);
    assert.ok(!calls.some((c) => c.forRepo === false), "Everywhere is never written");

    // A refused fold writes nothing, so nothing is put back (undo as one is proven by foldUndo below and the Settings test).
    const undone = new Menu();
    undone.init({}, cx);
    undone.roster = ROSTER;
    undone.client = fakeClient(dir, (key, value, also) => value === "claude");
    await undone.switchTo("claude");
    assert.equal(undone.client.calls.length, 1, "a refused fold is one request and nothing is put back");
  } finally {
    herdr.reset();
  }
});

test("SHP-236: putting back a folded switch is ONE write, program first", () => {
  const back = foldUndo([
    { key: "roles.coordinator.model", prior: "opus", repo: true },
    { key: "roles.coordinator.agent", prior: "claude", repo: true },
    { key: "roles.coordinator.effort", prior: null, repo: true },
  ]);
  assert.equal(back.length, 1);
  assert.equal(back[0].key, "roles.coordinator.agent");
  assert.equal(back[0].value, "claude");
  assert.deepEqual(back[0].also.map((w) => [w.key, w.value]), [["roles.coordinator.effort", null], ["roles.coordinator.model", "opus"]]);
  // Everywhere writes are never folded.
  assert.equal(foldUndo([{ key: "a.agent", prior: "x", repo: false }, { key: "b.model", prior: null, repo: false }]).length, 2);
});

test("SHP-236: the chat button sends the same single write", async () => {
  const { default: Chat } = await import("../mods/shprd-chat/main.js");
  const herdr = await import("herdr");
  herdr.reset();
  const chat = new Chat();
  chat.init({}, { focus_handle: () => ({ is_focused: () => false }), sleep: async () => {}, notify: () => {}, timer: { every: () => ({ cancel() {} }), after: () => ({ cancel() {} }) }, spawn: () => ({ cancel() {} }) });
  chat.doc = ON_CODEX;
  chat.roster = ROSTER;
  chat.refresh = () => {};
  const planned = foldRepoSwitch(coordinatorSwitch(ON_CODEX, "claude", ROSTER).writes);
  chat.picked = { value: { agent: "claude", model: null, effort: null, fast: false, perm: null } };
  chat.client = fakeClient("/nowhere");
  chat.client.restartCoordinator = async () => {};
  await chat.applyPick();
  assert.equal(chat.client.calls.length, 1, "one request");
  assert.deepEqual(chat.client.calls[0].also.map((w) => w.key), planned[0].also.map((w) => w.key));
});
