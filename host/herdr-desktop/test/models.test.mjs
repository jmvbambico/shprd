// The Settings dropdowns, driven the way the window drives them: a click goes to
// the element pressed and then up through every ancestor until one stops it.
//
//   node --import ./test/boot.mjs --test test/
//
// SHPR-43: every picker button in the dialog used to leave its click to bubble to
// the panel's own handler, which put the list away in the same click, so no
// dropdown could be seen to open. The generic test here clicks every clickable
// element of every page and asks that each one takes its click; the rest drive the
// popup mod, the inline rename and the restart notice.

import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

import * as herdr from "herdr";
import { record, walk, click } from "gpui-kit";

import Settings from "../mods/shprd-settings/main.js";
import ModelMenu from "../mods/shprd-models/main.js";
import {
  PICK_KEY,
  chooseModel,
  coordinatorRunning,
  detectedPrograms,
  levelsFor,
  menusOf,
  modelRows,
  restartNotice,
  SELECT_HARNESS,
  lineLabel,
  lineWrites,
  lineWritesIn,
  menuHeight,
  nextLineProgram,
  parseLine,
  encodeLine,
  selectionLabel,
  selectionWrites,
  planRoleWrites,
  fittingWrites,
  foldRepoSwitch,
  coordinatorSwitch,
  sendWrites,
  switchFailure,
  LEVEL,
  SCOPES,
  scopeOf,
  newLine,
  defaultModel,
  withLine,
  workerLines,
} from "../mods/lib/settings.js";

const fixture = (name) =>
  JSON.parse(readFileSync(fileURLToPath(new URL(`./fixtures/${name}`, import.meta.url)), "utf8"));
const SETTINGS = fixture("settings.json");
const ROSTER = fixture("roster.json");
const PROMPTS = fixture("prompts.json");

function context() {
  const after = [];
  return {
    cx: {
      sleep: () => new Promise(() => {}),
      notify: () => {},
      focus_handle: () => ({ focus: () => {} }),
      spawn: () => ({ cancel: () => {} }),
      timer: {
        after: (ms, fn) => {
          after.push({ ms, fn });
          return { cancel: () => {} };
        },
        every: () => ({ cancel: () => {} }),
      },
    },
    after,
  };
}

/** A window with the service's answers already in it, drawn into a recorded tree. */
async function drawn(page = "agents", extra = {}) {
  herdr.reset();
  herdr.setProps({ overlay: "ov-1" });
  record(true);
  const run = context();
  const view = new Settings();
  view.init({ page }, run.cx);
  view.cx = run.cx;
  await new Promise((resolve) => setTimeout(resolve, 0));
  view.failure = null;
  view.settings = SETTINGS;
  view.roster = ROSTER;
  view.prompts = PROMPTS;
  view.loading = true; // no read of a service that is not there
  view.loadedAt = Date.now();
  view.page = page;
  const calls = [];
  view.client = {
    calls,
    putSetting: async (key, value, forRepo) => {
      calls.push({ key, value, forRepo });
      return { outcome: "stored", settings: SETTINGS };
    },
    restartCoordinator: async () => {
      calls.push({ restart: true });
    },
    prompt: async (id) => ({ id, text: "words", state: "default", path: `/p/${id}.md` }),
    prompts: async () => PROMPTS,
    call: async () => ({}),
  };
  Object.assign(view, extra);
  return { view, calls, ...run, tree: () => view.render() };
}

test.afterEach(() => record(false));

test("every clickable control of every page takes its click (the cause of the dead dropdowns)", async () => {
  for (const page of ["agents", "tasks", "prompts", "remote"]) {
    const { tree } = await drawn(page);
    const root = tree();
    const ids = walk(root).filter((node) => node.click && node.idv).map((node) => node.idv);
    assert.ok(ids.length > 0, `${page} has clickable controls`);
    for (const id of ids) {
      // the page list, the panel itself and the backdrop are not controls
      if (id === "shprd-settings" || id === "shprd-settings-root") continue;
      const { stopped } = click(root, id);
      assert.ok(stopped, `${page}: ${id} must stop its click, or the panel's own handler runs with it`);
    }
  }
});

test("a click on a role's model button opens the menu popup, and nothing else closes it", async () => {
  const { view, tree } = await drawn("agents");
  const root = tree();
  // the button remembers where it was pressed, as the window's mouse down tells it
  view.rec("model-coordinator").at = { x: 600, y: 200, width: 120, height: 28 };
  const { stopped } = click(root, "model-coordinator");
  assert.ok(stopped);
  assert.equal(herdr.OVERLAYS.length, 1);
  const popup = herdr.OVERLAYS[0];
  assert.equal(popup.mod, "shprd-models");
  assert.equal(popup.kind, "popup");
  assert.equal(popup.props.mode, "models");
  assert.equal(popup.props.key, "role:coordinator");
  assert.deepEqual(herdr.CLOSED, [], "the click that opened it did not close it");
});

test("the model menu's tabs are the installed programs only", () => {
  const roster = structuredClone(ROSTER);
  const hidden = roster.programs.find((program) => program.id === "pi");
  hidden.installed = false;
  const menus = menusOf(roster);
  assert.ok(!menus.order.includes("pi"), "an undetected program has no tab");
  assert.deepEqual(menus.order, detectedPrograms(roster).map((program) => program.id));
  assert.ok(menus.order.includes("claude"));
});

test("a pick writes program, model and level in order, and none of what did not change", () => {
  const menus = menusOf(ROSTER);
  const before = { agent: "claude", model: "opus", effort: "high", fast: false, perm: null };
  const after = chooseModel(menus, before, "claude", "sonnet");
  assert.deepEqual(selectionWrites("worker", before, after).map((w) => w.key), ["roles.worker.model"]);
  assert.equal(selectionLabel(menus, { ...before, effort: "high" }, ROSTER).includes("High"), true);
  // The tab's program first, then every other program with no listed models (a typed id is the only way to a model there).
  assert.deepEqual(modelRows(menus, "codex", "gpt-6-luna").map((row) => [row.agent, row.id, row.typed]), [
    ["codex", "gpt-6-luna", true],
    ["pi", "gpt-6-luna", true],
  ]);
  assert.ok(levelsFor(menus, before).length > 0);
});

test("the model menu answers each change through the shared key", async () => {
  herdr.reset();
  record(true);
  const menus = menusOf(ROSTER);
  herdr.setProps({
    mode: "models",
    key: "role:worker",
    overlay: "ov-9",
    current: { agent: "claude", model: "opus", effort: null, fast: false, perm: null },
    menus,
    icons: {},
    width: 460,
    height: 400,
  });
  const run = context();
  const menu = new ModelMenu();
  menu.init({}, run.cx);
  const root = menu.render();
  assert.ok(click(root, "m-claude-sonnet").stopped);
  let reply = herdr.shared(PICK_KEY);
  assert.equal(reply.key, "role:worker");
  assert.equal(reply.field, "selection");
  assert.equal(reply.value.model, "sonnet");
  const level = walk(menu.render()).find((node) => node.idv?.startsWith("level-"));
  assert.ok(level, "Reasoning offers the levels the model takes");
  assert.ok(click(menu.render(), level.idv.replace("level-", "level-")).stopped);
  reply = herdr.shared(PICK_KEY);
  assert.ok(reply.value.effort, "a level was picked");
  assert.deepEqual(herdr.CLOSED, [], "picking keeps the menu up");
});

test("inline rename: click opens the field, Enter saves, Esc cancels, blank is the built-in name", async () => {
  const { view, calls, after } = await drawn("agents");
  const role = (await import("../mods/lib/settings.js")).roles(SETTINGS, ROSTER).find((r) => r.id === "worker");
  view.startRename(role);
  assert.equal(view.renaming, "worker");
  const box = view.boxes.get("roles.worker.title");
  assert.equal(box.state.value(), role.title, "the field opens on the name shown");
  after.length = 0;

  // Esc: the old name is back and nothing is written
  box.state.set_value("Nope");
  view.cancelRename();
  assert.equal(view.renaming, null);
  assert.equal(box.state.value(), role.title);
  await view.writeBox("roles.worker.title");
  assert.equal(calls.length, 0, "Esc wrote nothing");

  // Enter: the trimmed name is written and the field closes
  view.startRename(role);
  box.state.set_value("  Dev  team ");
  box.state.handlers.get("submit")({}, {});
  await view.pump();
  assert.equal(view.renaming, null);
  assert.deepEqual(calls.at(-1), { key: "roles.worker.title", value: "Dev team", forRepo: false });

  // blank: the built-in name comes back (an empty write)
  view.startRename(role);
  box.state.set_value("   ");
  box.state.handlers.get("submit")({}, {});
  await view.pump();
  assert.deepEqual(calls.at(-1), { key: "roles.worker.title", value: "", forRepo: false });
});

test("the restart link shows whenever a coordinator runs; the applies-notice only after its own choice changed", async () => {
  const { view, tree } = await drawn("agents", { coordRunning: true });
  const has = () => walk(tree()).some((node) => node.idv === "restart-coordinator");
  const says = () =>
    walk(tree()).some((node) => node.kids.includes("Applies when the coordinator next starts."));
  assert.equal(has(), true, "always there while a coordinator runs");
  assert.equal(says(), false, "no notice before a change");
  // a worker change does not raise the notice
  await view.apply("roles.worker.model", "opus");
  assert.equal(says(), false);
  // the coordinator's does
  await view.apply("roles.coordinator.model", "opus");
  assert.equal(has(), true);
  assert.equal(says(), true);
  // restarting puts it away, and its answer shows on the coordinator's row alone
  const notices = () => walk(tree()).filter((node) => node.idv === "restart-notice").length;
  assert.equal(notices(), 1);
  const pending = view.restartCoordinator();
  await pending;
  assert.equal(has(), false);
  assert.equal(notices(), 1, "Restarted shows on the coordinator only");

  // no coordinator running: no link, and a change never raises it
  const idle = await drawn("agents", { coordRunning: false });
  await idle.view.apply("roles.coordinator.model", "opus");
  assert.equal(walk(idle.tree()).some((node) => node.idv === "restart-coordinator"), false);

  assert.equal(restartNotice({ changed: true, running: true }), true);
  assert.equal(restartNotice({ changed: true, running: false }), false);
  assert.equal(coordinatorRunning({ live_agents: [] }), false);
  assert.equal(coordinatorRunning({ live_agents: [{ role: "coordinator", state: "working" }] }), true);
});

test("a refused later write puts back what the choice already wrote", async () => {
  const { view, calls } = await drawn("agents");
  view.settings = structuredClone(SETTINGS);
  const before = view.settings.values.find((v) => v.key === "roles.worker.agent");
  before.source = "you";
  const held = before.value;
  view.client.putSetting = async (key, value, forRepo) => {
    calls.push({ key, value, forRepo });
    if (key === "roles.worker.model" && value === "bad-id") throw new Error("that model is not one codex has");
    return { outcome: "stored", settings: view.settings };
  };
  await view.applyBatch([
    { key: "roles.worker.agent", value: "codex" },
    { key: "roles.worker.model", value: "bad-id" },
  ]);
  await view.pump();
  assert.deepEqual(
    calls.map((c) => [c.key, c.value]),
    [
      ["roles.worker.agent", "codex"],
      ["roles.worker.model", "bad-id"],
      ["roles.worker.agent", held],
    ],
    "the program is put back after the model was refused",
  );
  assert.match(view.refusal.text, /not one codex has/, "the refusal still shows");
});

test("an undo the service refuses is said, not swallowed", async () => {
  const { view, calls } = await drawn("agents");
  view.settings = structuredClone(SETTINGS);
  view.settings.values.find((v) => v.key === "roles.worker.agent").source = "you";
  view.client.putSetting = async (key, value, forRepo) => {
    calls.push({ key, value, forRepo });
    if (key === "roles.worker.model") throw new Error("that model is not one codex has");
    if (calls.length === 3) throw new Error("the worker and the reviewer share a vendor");
    return { outcome: "stored", settings: view.settings };
  };
  await view.applyBatch([
    { key: "roles.worker.agent", value: "codex" },
    { key: "roles.worker.model", value: "bad-id" },
  ]);
  await view.pump();
  assert.match(view.refusal.text, /not one codex has/);
  assert.match(view.refusal.text, /putting roles\.worker\.agent back was refused too: the worker and the reviewer share a vendor/);
});

test("a typed word that is already a model's name is not offered as a new id", () => {
  const menus = menusOf(ROSTER);
  const first = menus.programs.claude.models[0];
  assert.deepEqual(modelRows(menus, "claude", first.name).filter((r) => r.typed), []);
});

test("a refused write drops the rest of its choice and closes the popup", async () => {
  const { view, calls } = await drawn("agents");
  const popup = herdr.openOverlay({ mod: "shprd-models", kind: "popup" });
  view.popup = popup;
  view.client.putSetting = async (key, value, forRepo) => {
    calls.push({ key, value, forRepo });
    throw new Error("the reviewer and the worker share a vendor");
  };
  await view.applyBatch([
    { key: "roles.reviewer.agent", value: "claude" },
    { key: "roles.reviewer.model", value: "opus" },
  ]);
  assert.equal(calls.length, 1, "the model after a refused program is not sent");
  assert.match(view.refusal.text, /share a vendor/);
  assert.deepEqual(herdr.CLOSED, [popup]);
  assert.equal(view.popup, null);
});

// -- SHPR-44: several worker programs, a reviewer fallback, a program dropdown ----

/** The fixture's settings with these rows set (a row replaces the one of its key). */
function withRows(rows) {
  const document = structuredClone(SETTINGS);
  for (const [key, value, source = "you"] of rows) {
    const row = document.values.find((entry) => entry.key === key);
    if (row) Object.assign(row, { value, source });
    else document.values.push({ key, value, source });
  }
  return document;
}

test("a stored line reads and writes back as the same line", () => {
  const line = { agent: "codex", model: "gpt-6-luna", effort: "high", fast: true, perm: "auto" };
  assert.deepEqual(parseLine(encodeLine(line)), line);
  assert.deepEqual(parseLine("pi/commandcode/z-ai/glm"), { agent: "pi", model: "commandcode/z-ai/glm", effort: null, fast: false, perm: null });
  assert.deepEqual(parseLine("kilo"), { agent: "kilo", model: null, effort: null, fast: false, perm: null });
  assert.equal(parseLine("|model"), null);
  assert.equal(parseLine(""), null);
});

test("the worker's lines are its own pick, then agents; the old fallback reads as lines too", () => {
  assert.deepEqual(workerLines(SETTINGS).map((line) => line.agent), ["pi"]);
  const two = withRows([["roles.worker.agents", ["codex|gpt-6-luna||1|auto", "claude"]]]);
  const lines = workerLines(two);
  assert.deepEqual(lines.map((line) => line.agent), ["pi", "codex", "claude"]);
  assert.equal(lines[1].fast, true);
  assert.equal(lines[1].perm, "auto");
  // A file written before lines existed: the fallback programs follow the first.
  const old = withRows([["roles.worker.fallback", ["codex", "claude"]]]);
  assert.deepEqual(workerLines(old).map((line) => line.agent), ["pi", "codex", "claude"]);
  // A program is listed once.
  const twice = withRows([["roles.worker.agents", ["pi", "codex"]]]);
  assert.deepEqual(workerLines(twice).map((line) => line.agent), ["pi", "codex"]);
});

test("a line label leads with the program, then the model and the level", () => {
  const menus = menusOf(ROSTER);
  assert.equal(lineLabel(menus, { agent: "claude", model: "haiku", effort: "high" }, ROSTER), "Claude Code · Haiku 5.5 · High");
  assert.equal(lineLabel(menus, { agent: "codex", model: null, effort: null }, ROSTER), "Codex");
  assert.equal(lineLabel(menus, { agent: null }, ROSTER), "Select Harness");
  assert.equal(SELECT_HARNESS, "Select Harness");
});

test("adding a line writes agents with the next free program; removing one writes it back", () => {
  const next = nextLineProgram(SETTINGS, ROSTER);
  assert.equal(next, "claude", "pi has a line, claude is the first program that has none");
  const added = [...workerLines(SETTINGS), { agent: next, model: null, effort: null, fast: false, perm: null }];
  assert.deepEqual(lineWrites(SETTINGS, "worker", added).map((w) => [w.key, w.value]), [
    ["roles.worker.agents", ["claude|||"+"|"]],
  ]);
  // A line past the end is appended (the first program of an unset role).
  assert.deepEqual(withLine([], 0, "x"), ["x"]);
  const doc = withRows([["roles.worker.agents", ["claude|||", "codex|||"]]]);
  const lines = workerLines(doc);
  const removed = withLine(lines, 1, null);
  assert.deepEqual(lineWrites(doc, "worker", removed).map((w) => [w.key, w.value]), [
    ["roles.worker.agents", ["codex||||"]],
  ]);
  // Removing the first line promotes the next into the role's own fields.
  const promoted = lineWrites(doc, "worker", withLine(lines, 0, null)).map((w) => [w.key, w.value]);
  assert.ok(promoted.some(([key, value]) => key === "roles.worker.agent" && value === "claude"));
  assert.deepEqual(promoted.at(-1), ["roles.worker.agents", ["codex||||"]]);
  // The old fallback list is emptied by the first edit, so it cannot come back.
  const old = withRows([["roles.worker.fallback", ["codex"]]]);
  const writes = lineWrites(old, "worker", withLine(workerLines(old), 1, null));
  assert.deepEqual(writes.at(-1), { key: "roles.worker.fallback", value: [], prior: ["codex"] });
  // No program left to add: no "+".
  const all = withRows([["roles.worker.agents", ["claude", "codex", "kilo", "opencode"]]]);
  assert.equal(nextLineProgram(all, ROSTER), null);
});

test("a reviewer holds lines like a worker: its old fallback reads as line 2 and migrates on a write", () => {
  const old = withRows([["roles.reviewer.fallback", ["codex/gpt-6-luna"]]]);
  const lines = workerLines(old, "reviewer");
  assert.deepEqual(lines.map((line) => [line.agent, line.model]), [["claude", "sonnet"], ["codex", "gpt-6-luna"]]);
  assert.deepEqual(lineWrites(old, "reviewer", lines).map((w) => [w.key, w.value]), [
    ["roles.reviewer.agents", ["codex|gpt-6-luna|||"]],
    ["roles.reviewer.fallback", []],
  ]);
});

test("the Worker (s) row shows a picker per line, a + while a program is free, and × when there are two", async () => {
  const one = await drawn("agents");
  let ids = walk(one.tree()).map((node) => node.idv).filter(Boolean);
  assert.ok(ids.includes("line-worker-0"));
  assert.ok(ids.includes("add-line-worker"), "the + is there");
  assert.ok(!ids.some((id) => id.startsWith("remove-line-worker")), "the last line has no ×");
  assert.ok(!ids.some((id) => id.startsWith("chain-worker-")), "one line: no gutter");
  const two = await drawn("agents", { settings: withRows([["roles.worker.agents", ["codex"]]]) });
  ids = walk(two.tree()).map((node) => node.idv).filter(Boolean);
  assert.ok(ids.includes("line-worker-1"));
  assert.ok(ids.includes("remove-line-worker-0") && ids.includes("remove-line-worker-1"));
  assert.ok(!ids.includes("fallback-worker"), "the worker's separate Fallback control is gone");
  assert.ok(ids.some((id) => id.startsWith("chain-worker-")), "two lines: a gutter");
});

/** The nodes from `root` down to the one with id `id`, root first. */
function pathTo(root, id) {
  const visit = (el, trail) => {
    const node = el?.__node;
    if (!node) return null;
    const here = [...trail, node];
    if (node.idv === id) return here;
    for (const kid of node.kids) {
      const found = visit(kid, here);
      if (found) return found;
    }
    return null;
  };
  return visit(root, []);
}

/** What a line row ends with, from its right edge in: the widths of its last elements. */
function endOf(view, id) {
  const trail = pathTo(view.tree(), id);
  const row = trail[trail.length - 2];
  const last = row.kids[row.kids.length - 1].__node;
  return { pr: row.calls.filter(([n]) => n === "pr").map(([, v]) => v), lastIs: last.idv, lastW: last.calls.find(([n]) => n === "w")?.[1] ?? null };
}

test("every role ends at one right edge: a lone line's ⌄ takes the × column, and + sits in it", async () => {
  const one = await drawn("agents");
  // One line: no × slot after the button (a spacer would push the ⌄ 24 px in), a 1 px inset puts the ⌄ in the × glyph's column.
  const lone = endOf(one, "line-worker-0");
  assert.equal(lone.lastIs, "line-worker-0", "the button is the last element");
  assert.deepEqual(lone.pr, [1]);
  const assistant = endOf(one, "model-coordinator");
  assert.equal(assistant.lastIs, "model-coordinator");
  assert.deepEqual(assistant.pr, [1]);
  // Two lines: the × slot is last and as wide as the + slot below.
  const two = await drawn("agents", { settings: withRows([["roles.worker.agents", ["codex"]]]) });
  const first = endOf(two, "line-worker-0");
  assert.equal(first.lastW, 24, "the × slot");
  assert.deepEqual(first.pr, []);
  for (const view of [one, two]) {
    const trail = pathTo(view.tree(), "add-line-worker");
    const box = trail.find((n) => n.idv === "add-line-box-worker");
    assert.ok(!box.calls.some(([n]) => n === "pr"), "no extra right padding on the + row");
    const plus = trail[trail.length - 1].kids[1].__node;
    assert.equal(plus.calls.find(([n]) => n === "w")?.[1], 24, "the + slot is as wide as the × slot");
  }
});

test("two or more lines draw a numbered gutter; a worker with three, a reviewer with two", async () => {
  const three = await drawn("agents", {
    settings: withRows([
      ["roles.worker.agents", ["codex", "kilo"]],
      ["roles.reviewer.agents", ["codex"]],
    ]),
  });
  const ids = walk(three.tree()).map((node) => node.idv).filter(Boolean);
  for (const at of [0, 1, 2]) assert.ok(ids.includes(`chain-worker-${at}`), `worker line ${at + 1}`);
  for (const at of [0, 1]) assert.ok(ids.includes(`chain-reviewer-${at}`), `reviewer line ${at + 1}`);
  assert.ok(!ids.includes("chain-worker-3"));
  assert.ok(ids.includes("chain-note"), "the one generic note");
  assert.ok(!ids.some((id) => id.startsWith("instructions-")), "no Edit instructions button");
  assert.ok(!ids.includes("fallback-reviewer"), "no Fallback picker on the reviewer");
});

test("the + adds a line, the line's menu opens with the program taken, a pick replaces it, × removes it", async () => {
  const { view, calls, tree } = await drawn("agents");
  assert.ok(click(tree(), "add-line-worker").stopped);
  await view.pump();
  assert.deepEqual(calls.at(-1), { key: "roles.worker.agents", value: ["claude|||"+"|"], forRepo: false });

  view.settings = withRows([["roles.worker.agents", ["claude|||"+"|"]]]);
  view.rec("line-worker-1").at = { x: 600, y: 300, width: 200, height: 28 };
  click(view.render(), "line-worker-1");
  const popup = herdr.OVERLAYS.at(-1);
  assert.equal(popup.props.key, "line:worker:1");
  assert.deepEqual(popup.props.taken, ["pi"], "the program the other line runs is not pickable");
  assert.equal(popup.props.light, false);

  // the menu answers with the new selection; the window writes the list
  view.handleReply({ key: "line:worker:1", field: "selection", value: { agent: "codex", model: "gpt-6-luna", effort: null, fast: false, perm: null }, at: 1 });
  await view.pump();
  assert.deepEqual(calls.at(-1), { key: "roles.worker.agents", value: ["codex|gpt-6-luna|||"], forRepo: false });

  view.settings = withRows([["roles.worker.agents", ["codex|gpt-6-luna|||"]]]);
  click(view.render(), "remove-line-worker-1");
  await view.pump();
  assert.deepEqual(calls.at(-1), { key: "roles.worker.agents", value: [], forRepo: false });
});

test("a reviewer's line writes roles.reviewer.agents like a worker's", async () => {
  const { view, calls, tree } = await drawn("agents");
  assert.ok(click(tree(), "add-line-reviewer").stopped);
  await view.pump();
  assert.equal(calls.at(-1).key, "roles.reviewer.agents");
  view.settings = withRows([["roles.reviewer.agents", ["codex"]]]);
  click(view.render(), "remove-line-reviewer-1");
  await view.pump();
  assert.deepEqual(calls.at(-1), { key: "roles.reviewer.agents", value: [], forRepo: false });
});

test("the program selector is a dropdown listing every detected program, not tabs", () => {
  herdr.reset();
  record(true);
  const roster = structuredClone(ROSTER);
  // a machine with many CLIs: ten more detected programs
  for (let i = 0; i < 10; i += 1) roster.programs.push({ ...roster.programs[0], id: `extra${i}`, name: `Extra ${i}`, models: [] });
  const menus = menusOf(roster);
  herdr.setProps({
    mode: "models",
    key: "line:worker:0",
    overlay: "ov-7",
    current: { agent: "claude", model: "haiku", effort: null, fast: false, perm: null },
    menus,
    icons: {},
    width: 460,
    height: 500,
    taken: ["codex"],
  });
  const menu = new ModelMenu();
  menu.init({}, context().cx);
  const ids = () => walk(menu.render()).map((node) => node.idv).filter(Boolean);
  assert.ok(ids().includes("program-select"));
  assert.ok(!ids().some((id) => id.startsWith("tab-")), "no row of tabs");
  assert.ok(!ids().some((id) => id.startsWith("program-claude")), "closed: the list is not drawn");
  assert.ok(ids().includes("m-claude-haiku"), "Haiku is listed for Claude");
  assert.ok(click(menu.render(), "program-select").stopped);
  const open = ids();
  for (const program of menus.order) assert.ok(open.includes(`program-${program}`), `${program} is in the dropdown`);
  assert.ok(!open.some((id) => id.startsWith("m-")), "the programs take the models' place while open");
  // a program another line runs is not pickable
  click(menu.render(), "program-codex");
  assert.equal(menu.tab, "claude", "a taken program is refused");
  assert.ok(click(menu.render(), "program-kilo").stopped);
  assert.equal(menu.tab, "kilo");
  assert.ok(ids().some((id) => id.startsWith("m-kilo-")), "kilo's models are listed");
  // the popup is as tall as the longest list, a program list included
  assert.ok(menuHeight(menus) >= menuHeight(menusOf(ROSTER)));
});

test("a light menu (the reviewer's fallback) has None and no Reasoning, Fast or Permissions, and closes on a pick", () => {
  herdr.reset();
  record(true);
  herdr.setProps({
    mode: "models",
    key: "fb:reviewer",
    overlay: "ov-8",
    current: { agent: null, model: null, effort: null, fast: false, perm: null },
    menus: menusOf(ROSTER),
    icons: {},
    width: 460,
    height: 400,
    light: true,
    allowNone: true,
  });
  const menu = new ModelMenu();
  menu.init({}, context().cx);
  const ids = walk(menu.render()).map((node) => node.idv).filter(Boolean);
  assert.ok(ids.includes("none"));
  assert.ok(!ids.includes("fast") && !ids.includes("perms") && !ids.some((id) => id.startsWith("level-")));
  assert.ok(menuHeight(menusOf(ROSTER), { light: true, none: true }) < menuHeight(menusOf(ROSTER)));
  click(menu.render(), "m-claude-haiku");
  assert.equal(herdr.shared(PICK_KEY).value.model, "haiku");
  assert.deepEqual(herdr.CLOSED, ["ov-8"], "a pick closes a light menu");
  herdr.reset();
  click(menu.render(), "none");
  assert.equal(herdr.shared(PICK_KEY).value, null);
});

test("changing a program writes the old model, level and mode out before the new program in", () => {
  const writes = selectionWrites(
    "worker",
    { agent: "claude", model: "opus", effort: "high", fast: false, perm: "plan" },
    { agent: "pi", model: "Command Code/z-ai/glm-5.3-flash", effort: null, fast: false, perm: null },
  );
  assert.deepEqual(
    writes.map((w) => `${w.key.split(".")[2]}=${w.value}`),
    ["model=null", "effort=null", "perm=null", "agent=pi", "model=Command Code/z-ai/glm-5.3-flash"],
  );
});

test("a program that needs a provider is added with a model of a vendor the other role does not run", () => {
  const roster = {
    programs: [
      { id: "claude", name: "Claude Code", installed: true, vendor: "anthropic", multi_model: false, needs_provider: false, models: [], efforts: [], permissions: [] },
      {
        id: "pi", name: "Pi", installed: true, vendor: "pi", multi_model: true, needs_provider: true, efforts: [], permissions: [],
        models: [
          { id: "Command Code/deepseek/deepseek-v4.1-flash", name: "DeepSeek", efforts: [], fast: false, vendor: "deepseek" },
          { id: "Command Code/z-ai/glm-5.3-flash", name: "GLM", efforts: [], fast: false, vendor: "zhipu" },
        ],
      },
    ],
  };
  assert.equal(defaultModel(roster, "claude"), null);
  assert.equal(defaultModel(roster, "pi", []), "Command Code/deepseek/deepseek-v4.1-flash");
  assert.equal(defaultModel(roster, "pi", ["deepseek"]), "Command Code/z-ai/glm-5.3-flash");
  const doc = withRows([["roles.worker.agent", "claude"], ["roles.worker.model", null]]);
  assert.equal(newLine(doc, roster, "reviewer").agent, "pi");
  assert.equal(newLine(doc, roster, "reviewer").model, "Command Code/deepseek/deepseek-v4.1-flash");
});

test("SHP-233 MD15: a switch for one repo keeps the Everywhere values; an Everywhere switch clears what does not fit", () => {
  const document = {
    values: [
      { key: "roles.worker.agent", value: "claude", source: "you" },
      { key: "roles.worker.model", value: "opus", source: "you" },
      { key: "roles.worker.effort", value: "high", source: "repo_entry", yours: "low" },
    ],
  };
  const before = { agent: "claude", model: "opus", effort: "high", fast: false, perm: null };
  const after = { agent: "pi", model: "glm", effort: null, fast: false, perm: null };
  const repo = planRoleWrites(document, "worker", before, after, "repo");
  assert.equal(repo.blocked, null);
  assert.ok(repo.writes.every((w) => w.repo === true), "every write goes to the repo's own entry");
  assert.ok(repo.writes.some((w) => w.key === "roles.worker.agent" && w.value === "pi"));
  assert.ok(repo.writes.some((w) => w.key === "roles.worker.model" && w.value === "glm"));
  // Nothing is written to the Everywhere layer: its model stays.
  assert.ok(!repo.writes.some((w) => w.repo === false));
  // Everywhere clears the repo's own level where it lives.
  const you = planRoleWrites(document, "worker", before, after, "you");
  assert.equal(you.blocked, null);
  assert.ok(you.writes.some((w) => w.key === "roles.worker.effort" && w.value === null && w.repo === true));
  assert.ok(you.writes.some((w) => w.key === "roles.worker.agent" && w.repo === false));
});

test("SHP-233 MD15: Settings, the tab menu and the chat button give the same writes", async () => {
  const { coordinatorSwitch } = await import("../mods/lib/settings.js");
  const doc = {
    values: [
      { key: "roles.coordinator.agent", value: "claude", source: "repo_entry" },
      { key: "roles.coordinator.model", value: "opus", source: "you" },
    ],
  };
  const before = { agent: "claude", model: "opus", effort: null, fast: false, perm: null };
  const after = { agent: "pi", model: null, effort: null, fast: false, perm: null };
  const settings = planRoleWrites(doc, "coordinator", before, after, "repo").writes; // Settings and chat call this
  const menu = coordinatorSwitch(doc, "pi").writes; // the tab menu
  assert.deepEqual(menu, settings);
  assert.ok(!settings.some((w) => w.repo === false && w.key.endsWith(".model")), "Everywhere model untouched");
  // The line writer Settings uses for the worker's lines agrees too.
  const lines = lineWritesIn(doc, "coordinator", [after], true);
  assert.equal(lines.blocked, null);
  assert.ok(lines.writes.every((w) => w.repo !== false));
});

test("the level dropdown draws the scope words a refusal names, and offers the same two", async () => {
  const { tree } = await drawn("agents", { scope: "repo" });
  const level = walk(tree()).find((node) => node.idv === "level");
  assert.ok(level, "the agents page has the level switch");
  const words = (node) => [
    ...node.kids.filter((kid) => typeof kid === "string"),
    ...node.kids.flatMap((kid) => (kid?.__node ? words(kid.__node) : [])),
  ];
  assert.ok(words(level).includes(scopeOf("repo").word), "the switch shows This repo");
  click(tree(), "level");
  const opened = herdr.OVERLAYS.at(-1);
  assert.equal(opened?.props?.key, "scope");
  assert.deepEqual(
    opened.props.options.map((option) => option.label),
    SCOPES.map((scope) => scope.word),
    "the choices are SCOPES' words: Everywhere and This repo",
  );
});

test("a switch whose later write is refused puts back what it wrote, newest first", async () => {
  const document = {
    values: [
      { key: "roles.coordinator.agent", value: "claude", source: "repo_entry" },
      { key: "roles.coordinator.model", value: "opus", source: "repo_entry" },
      { key: "roles.coordinator.effort", value: "high", source: "you" },
    ],
  };
  const writes = [
    { key: "roles.coordinator.model", value: null },
    { key: "roles.coordinator.effort", value: null },
    { key: "roles.coordinator.agent", value: "pi" },
  ];
  const calls = [];
  const refusing = async (key, value, forRepo, also) => {
    calls.push([key, value, forRepo, ...(also ? [also.map((w) => [w.key, w.value])] : [])]);
    if (key === "roles.coordinator.agent" && value === "pi") {
      throw Object.assign(new Error("they are both anthropic"), { code: "refused" });
    }
  };
  const sent = await sendWrites(refusing, document, writes, true);
  assert.equal(sent.error.message, "they are both anthropic");
  assert.equal(sent.noAnswer, false);
  assert.deepEqual(sent.stuck, []);
  assert.deepEqual(calls, [
    ["roles.coordinator.model", null, true],
    ["roles.coordinator.effort", null, true],
    ["roles.coordinator.agent", "pi", true],
    // Undone newest first, each to what this repo's layer held: the effort was
    // the person's own, so the repo's layer held nothing for it.
    // ... as ONE write: the service judges them together.
    ["roles.coordinator.effort", null, true, [["roles.coordinator.model", "opus"]]],
  ]);
  assert.equal(switchFailure(sent, "they are both anthropic"), "they are both anthropic");
});

test("a switch that gets no answer undoes nothing against a service that is not there", async () => {
  const calls = [];
  const silent = async (key, value) => {
    calls.push(key);
    if (value === "pi") throw Object.assign(new Error("No answer from shprd"), { code: "no-answer" });
  };
  const writes = [
    { key: "roles.coordinator.model", value: null },
    { key: "roles.coordinator.agent", value: "pi" },
  ];
  const sent = await sendWrites(silent, { values: [] }, writes, true);
  assert.equal(sent.noAnswer, true);
  assert.deepEqual(calls, ["roles.coordinator.model", "roles.coordinator.agent"], "no undo is sent");
  assert.match(switchFailure(sent, "No answer from shprd."), /may have been saved/);
});

test("a putting back that is refused too is named in the failure line", async () => {
  const document = { values: [{ key: "roles.coordinator.model", value: "opus", source: "repo_entry" }] };
  const put = async (key, value) => {
    if (value === "pi" || value === "opus") throw Object.assign(new Error("no"), { code: "refused" });
  };
  const writes = [
    { key: "roles.coordinator.model", value: null },
    { key: "roles.coordinator.agent", value: "pi" },
  ];
  const sent = await sendWrites(put, document, writes, true);
  assert.deepEqual(sent.stuck, ["roles.coordinator.model"]);
  assert.match(switchFailure(sent, "no"), /putting roles\.coordinator\.model back was refused too/);
  // A write that all goes through is no failure.
  const ok = await sendWrites(async () => {}, document, writes, true);
  assert.equal(ok.error, null);
});

// -- SHP-148 D31: Worker/Reviewer lines check the inherited value like a role row --

test("D31 / SHP-233: a line switch in This repo is written, never refused, and keeps Everywhere", () => {
  const doc = {
    values: [
      { key: "roles.worker.agent", value: "claude", source: "you" },
      { key: "roles.worker.model", value: "opus", source: "you" },
    ],
  };
  const lines = [{ agent: "pi", model: null, effort: null, fast: false, perm: null }];
  const repo = lineWritesIn(doc, "worker", lines, true);
  assert.equal(repo.blocked, null);
  assert.ok(repo.writes.some((w) => w.key === "roles.worker.agent" && w.value === "pi" && w.repo === true));
  assert.ok(!repo.writes.some((w) => w.repo === false));
  const everywhere = lineWritesIn(doc, "worker", lines, false);
  assert.equal(everywhere.blocked, null);
  assert.ok(everywhere.writes.some((w) => w.key === "roles.worker.agent" && w.value === "pi"));
});

test("SHP-235: a per-repo switch gives the repo values that fit the new program and leaves Everywhere alone", () => {
  const roster = {
    programs: [
      { id: "claude", name: "Claude", installed: true, models: [{ id: "opus", name: "Opus", efforts: ["low", "high", "max"], fast: true }], efforts: [], permissions: [{ id: "plan" }, { id: "acceptEdits" }], default_permission: "plan" },
      {
        id: "codex", name: "Codex", installed: true, efforts: [], fast: false,
        models: [{ id: "gpt-5.2-codex", name: "GPT", efforts: ["low", "medium", "high"], fast: false }],
        permissions: [{ id: "read-only" }, { id: "auto" }], default_permission: "auto",
      },
    ],
  };
  const document = {
    values: [
      { key: "roles.coordinator.agent", value: "claude", source: "repo_entry", yours: "claude" },
      { key: "roles.coordinator.model", value: "opus", source: "you" },
      { key: "roles.coordinator.effort", value: "max", source: "you" },
      { key: "roles.coordinator.fast", value: true, source: "you" },
      { key: "roles.coordinator.perm", value: "acceptEdits", source: "you" },
    ],
  };
  const before = { agent: "claude", model: "opus", effort: "max", fast: true, perm: "acceptEdits" };
  const after = { agent: "codex", model: null, effort: null, fast: false, perm: null };
  const { writes } = planRoleWrites(document, "coordinator", before, after, "repo", roster);
  const at = (key) => writes.findLast((w) => w.key === `roles.coordinator.${key}`);
  assert.ok(writes.every((w) => w.repo === true), "nothing reaches Everywhere");
  assert.equal(at("agent").value, "codex");
  assert.equal(at("model").value, "gpt-5.2-codex", "codex is not left under opus");
  assert.equal(at("effort").value, "high", "the nearest level the model offers");
  assert.equal(at("fast").value, false);
  assert.equal(at("perm").value, "auto", "an access mode codex lacks gives its default");
  // The tab menu agrees.
  assert.deepEqual(coordinatorSwitch(document, "codex", roster).writes.map((w) => [w.key, w.value]),
    writes.map((w) => [w.key, w.value]));
  // Values that already fit are left to inherit.
  const fits = { values: [{ key: "roles.coordinator.agent", value: "codex", source: "you" }] };
  assert.deepEqual(fittingWrites(fits, "coordinator", { agent: "codex" }, roster), []);
});

test("SHP-235: a repo program switch is sent as one write that carries the values it takes", async () => {
  const document = { values: [{ key: "roles.coordinator.agent", value: "claude", source: "repo_entry" }] };
  const writes = [
    { key: "roles.coordinator.perm", value: null, prior: "auto", repo: true },
    { key: "roles.coordinator.agent", value: "codex", prior: "claude", repo: true },
    { key: "roles.coordinator.perm", value: "read-only", prior: null, repo: true },
  ];
  const folded = foldRepoSwitch(writes);
  assert.equal(folded.length, 1);
  assert.deepEqual(folded[0].also.map((w) => w.key), ["roles.coordinator.agent", "roles.coordinator.perm"]);
  const calls = [];
  const sent = await sendWrites(async (...args) => calls.push(args), document, writes, true);
  assert.equal(sent.error, null);
  assert.equal(calls.length, 1, "one request, so the service judges them together");
  assert.equal(calls[0][3].length, 2);
  // Everywhere writes are never folded.
  assert.equal(foldRepoSwitch([{ key: "roles.coordinator.agent", value: "codex", repo: false }]).length, 1);
});
