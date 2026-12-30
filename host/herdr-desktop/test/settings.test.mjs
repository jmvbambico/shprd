// Unit tests for the settings window's view model: the pages it lists, the level
// its writes go to, the roles table, the workflow keys of the Tasks page, the
// layers every value came from, the choices the pickers offer, a refusal's words
// and the template list.
//
//   node --import ./test/boot.mjs --test test/          (node 22+)
//   bun test --preload ./test/boot-bun.mjs test/        (bun)
//
// The fixtures are a real `shprd serve`'s answers, captured from a throwaway run
// (`test/fixtures/settings.json`, `roster.json`, `prompts.json`): a person's own
// file with picks for every role and one custom role, the shipped harness table
// with its catalogs, and the four templates this build ships. Nothing here
// invents a shape the service does not send; a program's catalog is cut to its
// first few models, because one of them lists hundreds and this file is read by
// tests, not by a picker.

import test from "node:test";
import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

import * as herdr from "herdr";
import { record, walk } from "gpui-kit";

import { Client, ServiceError, pendingDeadlines, reason } from "../mods/lib/client.js";
import {
  BUILTIN,
  CHANGED_HERE,
  LAYER,
  LEVEL,
  PAGES,
  PICKS,
  RANGE,
  SCOPES,
  TITLE,
  UNSET_LAYER,
  WORKFLOW,
  HIDDEN,
  ARCHIVE_PRESETS,
  CHAIN_NOTE,
  hasLines,
  SELECT_HARNESS,
  promptName,
  boxProblem,
  branchProblem,
  maskLink,
  ago,
  sessionRows,
  tunnelView,
  providerLabel,
  updatesView,
  AUTO_UPDATE_ABOUT,
  versionLine,
  qrBoxes,
  QR_MS,
  COPIED_MS,
  effortChoices,
  effortLevels,
  forRepo,
  health,
  layerOf,
  levelNote,
  modelChoices,
  outcomeOf,
  pageOf,
  LOOK_NOTE,
  lookRows,
  setLayoutOption,
  withLayoutOption,
  programChoices,
  programOf,
  promptLine,
  promptRows,
  nextLineProgram,
  plainRefusal,
  refused,
  reviewBlocks,
  reviewModelBlocks,
  roleIds,
  roleOf,
  roles,
  scopeOf,
  stepped,
  withRole,
  withoutRole,
  removeRoleWrites,
  cleanTitle,
  workflowRows,
} from "../mods/lib/settings.js";
import {
  openSettings,
  settingsWindow,
  settingsWindowClosed,
} from "../mods/lib/panel.js";
import { tone } from "../mods/lib/tokens.js";
import Settings from "../mods/shprd-settings/main.js";

/** One fixture, parsed. */
function fixture(name) {
  return JSON.parse(readFileSync(fileURLToPath(new URL(`./fixtures/${name}`, import.meta.url)), "utf8"));
}

/** The settings document a real `GET /api/settings` answered. */
const SETTINGS = fixture("settings.json");
/** The programs a real `GET /api/roster` answered. */
const ROSTER = fixture("roster.json");
/** The templates a real `GET /api/prompts` answered. */
const PROMPTS = fixture("prompts.json");

/** One role from the page's rows, by id. */
function role(id) {
  return roles(SETTINGS, ROSTER).find((entry) => entry.id === id);
}

/** One pick of one role. */
function pick(id, field) {
  return role(id).picks.find((entry) => entry.field === field);
}

// -- the roles table -------------------------------------------------------

test("the roles are the ones the settings resolve, in their order", () => {
  assert.deepEqual(roleIds(SETTINGS), ["coordinator", "worker", "reviewer", "docs"]);
  assert.deepEqual(
    roles(SETTINGS, ROSTER).map((entry) => entry.title),
    ["Orchestrator", "Worker (s)", "Reviewer (s)", "docs"],
  );
  assert.deepEqual(role("worker").picks.map((entry) => entry.field), PICKS);
});

test("a role this build does not ship reads as the person's own", () => {
  assert.equal(role("docs").custom, true);
  assert.equal(role("docs").kind, "helper");
  for (const id of BUILTIN) {
    assert.equal(role(id).custom, false, id);
  }
  assert.equal(role("reviewer").readonly, true, "the reviewer only reads");
});

test("one settings file with no order still shows the roles this build ships", () => {
  const shipped = SETTINGS.values.filter(
    (row) => row.key !== "roles.order" && !row.key.startsWith("roles.docs."),
  );
  assert.deepEqual(roleIds({ values: shipped }), BUILTIN);
  // A role whose keys are in the file but not in the order is kept, not lost.
  const stray = {
    values: [...shipped, { key: "roles.handyman.agent", value: "pi", source: "you" }],
  };
  assert.deepEqual(roleIds(stray), [...BUILTIN, "handyman"]);
});

test("every value says the layer that answered it, in the service's words", () => {
  assert.equal(layerOf("you"), "you");
  assert.equal(layerOf("built_in"), "built in");
  assert.equal(layerOf("repo_entry"), "this repo");
  assert.equal(layerOf(null), UNSET_LAYER);
  assert.deepEqual(Object.keys(LAYER), [
    "task",
    "repo_entry",
    "you",
    "legacy",
    "repo_file",
    "built_in",
  ]);
  assert.equal(pick("worker", "agent").layer, "you");
  assert.equal(pick("worker", "effort").layer, UNSET_LAYER, "nothing set the effort");
});

test("a program is shown by its name, and written by its id", () => {
  const agent = pick("worker", "agent");
  assert.equal(agent.key, "roles.worker.agent");
  assert.equal(agent.value, "pi");
  assert.equal(agent.display, "Pi");
  assert.equal(agent.note, null);
  // An unset role reads as one that has not chosen yet, not as a broken one.
  const empty = roles({ values: SETTINGS.values.filter((row) => row.key !== "roles.worker.agent") }, ROSTER);
  const worker = empty.find((entry) => entry.id === "worker");
  const unset = worker.picks.find((entry) => entry.field === "agent");
  assert.equal(unset.value, null);
  assert.equal(unset.display, "Not chosen yet");
  assert.match(unset.note, /Pick the program/);
});

test("the program picker offers every program the harness table defines", () => {
  assert.deepEqual(
    programChoices(ROSTER).map((choice) => choice.value),
    ["claude", "codex", "kilo", "opencode", "pi"],
  );
  assert.deepEqual(programChoices(ROSTER)[0], {
    value: "claude",
    label: "Claude Code",
    hint: "anthropic",
  });
  assert.equal(programOf(ROSTER, "pi").name, "Pi");
  assert.equal(programOf(ROSTER, "nope"), null);
});

test("a model picker offers the catalog's models after the program's default", () => {
  const claude = programOf(ROSTER, "claude");
  const choices = modelChoices(claude);
  assert.equal(choices.length, 6);
  assert.deepEqual(choices[0], { value: null, label: "The program's default", hint: null });
  assert.deepEqual(
    choices.slice(1).map((choice) => choice.value),
    ["fable", "opus", "opus[1m]", "sonnet", "haiku"],
  );
  assert.equal(choices[2].label, "Opus 5.5");

  const model = pick("coordinator", "model");
  assert.equal(model.value, "opus");
  assert.equal(model.display, "opus");
  assert.equal(model.source, "you");
  assert.equal(model.choices.length, 6);
});

test("a program whose catalog named no model still offers the default, and says why", () => {
  // pi lists its models itself; this service was started without its provider
  // configured, so the catalog came back with nothing.
  const pi = programOf(ROSTER, "pi");
  assert.deepEqual(pi.models, []);
  assert.match(pi.models_note, /type a model id/);
  const model = pick("worker", "model");
  assert.equal(model.value, "commandcode/z-ai/glm-5.3-flash");
  assert.equal(model.choices.length, 1, "the default is still a choice");
  assert.match(model.note, /type a model id/);
  assert.deepEqual(modelChoices(null), [], "no program, no choices");
});

test("an effort picker offers the model's own levels, and nothing where it takes none", () => {
  const claude = programOf(ROSTER, "claude");
  assert.deepEqual(effortChoices(claude, "opus").map((choice) => choice.value), [
    null,
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
  ]);
  assert.deepEqual(effortLevels(claude, "opus"), ["low", "medium", "high", "xhigh", "max"]);
  // A model the catalog does not name falls back to the program's own levels.
  assert.deepEqual(effortLevels(claude, "typed-by-hand"), ["low", "medium", "high", "xhigh", "max"]);
  // kilo takes no effort at all, so there is nothing to pick, and the row says so.
  assert.deepEqual(effortChoices(programOf(ROSTER, "kilo"), null), []);
  const kilo = roles(
    {
      values: SETTINGS.values.map((row) =>
        row.key === "roles.worker.agent" ? { ...row, value: "kilo" } : row,
      ),
    },
    ROSTER,
  ).find((entry) => entry.id === "worker");
  const effort = kilo.picks.find((entry) => entry.field === "effort");
  assert.deepEqual(effort.choices, []);
  assert.match(effort.note, /takes no effort level/);
  // A role with no program picked gets the picker's own hint.
  const noProgram = roles(
    { values: SETTINGS.values.filter((row) => row.key !== "roles.worker.agent") },
    ROSTER,
  ).find((entry) => entry.id === "worker");
  assert.match(
    noProgram.picks.find((entry) => entry.field === "effort").note,
    /Pick a program first/,
  );
});

test("a model that wants its provider says so", () => {
  const empty = roles({ values: SETTINGS.values.filter((row) => row.key !== "roles.worker.model") }, ROSTER);
  const worker = empty.find((entry) => entry.id === "worker");
  const model = worker.picks.find((entry) => entry.field === "model");
  assert.match(model.note, /provider\/model/);
});

// -- writing ---------------------------------------------------------------

test("a role is added and removed through the order alone", () => {
  assert.deepEqual(withRole(SETTINGS, "tester"), [
    "coordinator",
    "worker",
    "reviewer",
    "docs",
    "tester",
  ]);
  assert.equal(withRole(SETTINGS, "worker"), null, "an id already there is not added twice");
  assert.equal(withRole(SETTINGS, "order"), null, "`order` is the list, not a role");
  assert.equal(withRole(SETTINGS, "a.b"), null);
  assert.equal(withRole(SETTINGS, "  "), null);
  assert.deepEqual(withoutRole(SETTINGS, "docs"), [
    "coordinator",
    "worker",
    "reviewer",
  ]);
});

test("a refusal is the service's sentence, kept word for word", () => {
  // The exact text the service refuses a same-vendor review with.
  const service =
    "`roles.reviewer.agent` would be refused: worker role is anthropic (pi/claude-opus-5-5), " +
    "reviewer role is anthropic (claude/opus): they are both anthropic, so the review would not " +
    "be independent";
  const error = new ServiceError(service, { status: 409, code: "refused" });
  const shown = refused("roles.reviewer.agent", error);
  assert.equal(shown.key, "roles.reviewer.agent");
  assert.equal(shown.text, service, "the words are passed through, not summarised");
  assert.equal(shown.text, reason(error));
  // A transport failure says what it can, and never nothing.
  assert.match(refused("roles.worker.agent", new Error("the service did not answer")).text, /did not answer/);
});

test("a reviewer's list rules out the worker's vendor, so the refusal cannot be clicked into", () => {
  const document = fixture("settings.json");
  const row = document.values.find((entry) => entry.key === "roles.worker.agent");
  row.value = "claude";
  const first = reviewBlocks(document, ROSTER, "reviewer", 0);
  assert.deepEqual(Object.keys(first), ["claude"]);
  assert.match(first.claude, /same vendor as a Worker/);
  assert.deepEqual(Object.keys(reviewBlocks(document, ROSTER, "reviewer", 1)), ["claude"]);
  // Pi runs several vendors' models, so it is never ruled out; other roles are not held to the rule.
  assert.equal(reviewBlocks(document, ROSTER, "reviewer", 0).pi, undefined);
  assert.deepEqual(reviewBlocks(document, ROSTER, "worker", 0), {});
  // Add New never picks a program the rule rules out: the reviewer's second line is not claude.
  assert.equal(nextLineProgram(document, ROSTER, "reviewer"), "codex");
  // No worker program, no rule.
  row.value = null;
  assert.deepEqual(reviewBlocks(document, ROSTER, "reviewer", 0), {});
});

test("with cross-vendor review off, a same-vendor reviewer is offered; on, it stays ruled out", () => {
  const document = fixture("settings.json");
  document.values.find((entry) => entry.key === "roles.worker.agent").value = "claude";
  const switchRow = () => document.values.find((entry) => entry.key === "review.cross_vendor");
  // Turned off in the layer-resolved row (this repository's entry or Everywhere alike).
  for (const source of ["you", "repo_entry"]) {
    Object.assign(switchRow(), { value: false, source });
    assert.deepEqual(reviewBlocks(document, ROSTER, "reviewer", 0), {});
    assert.deepEqual(reviewBlocks(document, ROSTER, "reviewer", 1), {});
  }
  const roster = structuredClone(ROSTER);
  roster.programs.find((program) => program.id === "pi").models = [{ id: "a", name: "A", vendor: "anthropic" }];
  assert.deepEqual(reviewModelBlocks(document, roster, "reviewer", 0), {});
  // The reply of the switch's own write is the document the next pick is judged with.
  switchRow().value = true;
  assert.deepEqual(Object.keys(reviewBlocks(document, ROSTER, "reviewer", 0)), ["claude"]);
  assert.deepEqual(Object.keys(reviewModelBlocks(document, roster, "reviewer", 0)), ["pi/a"]);
});

test("a reviewer cannot pick a Pi model of the worker's vendor", () => {
  const document = fixture("settings.json");
  document.values.find((entry) => entry.key === "roles.worker.agent").value = "claude";
  const roster = structuredClone(ROSTER);
  const pi = roster.programs.find((program) => program.id === "pi");
  pi.models = [
    { id: "a", name: "A", vendor: "anthropic" },
    { id: "o", name: "O", vendor: "openai" },
  ];
  assert.deepEqual(Object.keys(reviewModelBlocks(document, roster, "reviewer", 0)), ["pi/a"]);
  assert.deepEqual(reviewModelBlocks(document, roster, "worker", 0), {});
});

test("a refusal is drawn in plain words, with no key path or backticks", () => {
  const later =
    "`roles.reviewer.agents` would be refused: the reviewer `reviewer`'s later line `claude` and the worker `worker` are both anthropic, so the review is not cross-vendor: pick a program from another family";
  assert.equal(
    plainRefusal(later, ROSTER),
    "Claude Code is the same vendor as a Worker (s) line; pick another harness for review.",
  );
  const first =
    "`roles.reviewer.agent` would be refused: the reviewer `reviewer` and the worker `worker` are both anthropic, so the review is not cross-vendor: set roles.reviewer.agent to a program from another family";
  assert.match(plainRefusal(first, ROSTER), /^The first Reviewer \(s\) line is the same vendor/);
  assert.equal(plainRefusal("`roles.x` would be refused: no `thing` here"), "no thing here");
  assert.doesNotMatch(plainRefusal(later), /`|roles\./);
});

test("a write says what it did", () => {
  assert.equal(outcomeOf({ outcome: "stored" }).text, "Saved");
  assert.equal(
    outcomeOf({ outcome: "equal_to_inherited" }).text,
    "That is what it inherits anyway, so the override here was removed",
  );
  assert.equal(outcomeOf({ outcome: "removed" }).text, "Removed: it inherits again");
  assert.equal(outcomeOf(null).text, "Saved");
});

test("the settings' own problems and skipped checks are shown, not hidden", () => {
  assert.deepEqual(health(SETTINGS), { problems: [], notChecked: null });
  const broken = {
    ...SETTINGS,
    problems: ["worker role is anthropic, reviewer role is anthropic: they are both anthropic"],
    not_checked: "no harness data directory: set SHPRD_DATA_DIR",
  };
  assert.deepEqual(health(broken).problems, broken.problems);
  assert.match(health(broken).notChecked, /SHPRD_DATA_DIR/);
});

// -- templates -------------------------------------------------------------

test("the template list says which prompts are the person's own", () => {
  const rows = promptRows(PROMPTS);
  assert.deepEqual(
    rows.map((row) => row.id),
    ["assistant", "worker", "reviewer", "backup"],
  );
  for (const row of rows) {
    assert.equal(row.word, "Default");
    assert.equal(row.edited, false);
    assert.equal(row.shipped, true);
    assert.equal(row.problem, null);
  }
  assert.equal(rows[1].about, "Does the work of one task on its own branch.");
  assert.match(rows[1].path, /prompts\/worker\.md$/);
});

test("an edited or unreadable template is marked as such", () => {
  const edited = promptRows({
    prompts: [
      { id: "worker", about: "the worker", path: "/p/worker.md", state: "edited", shipped: true },
      { id: "mine", path: "/p/mine.md", shipped: false },
      { id: "bad", path: "/p/bad.md", shipped: false, problem: "cannot read /p/bad.md" },
    ],
  });
  assert.equal(edited[0].word, "Edited");
  assert.equal(edited[0].edited, true);
  assert.equal(edited[1].word, "Default");
  assert.equal(edited[1].about, "a prompt of your own");
  assert.equal(edited[2].word, "Unreadable");
  assert.equal(edited[2].state, null);
  assert.match(edited[2].problem, /cannot read/);
});

test("the editor says what saving and resetting do", () => {
  assert.match(promptLine({ state: "edited" }), /never replaced by an upgrade/);
  assert.match(promptLine({ state: "default" }), /saving your own stores them/);
  // What a save just answered wins over what was read before it.
  assert.match(promptLine({ state: "edited" }, { state: "default" }), /default words/);
  assert.equal(promptLine(null), "");
});

test("a role key is read back as its role and field", () => {
  assert.deepEqual(roleOf("roles.worker.agent"), { id: "worker", field: "agent" });
  assert.equal(roleOf("roles.order"), null);
  assert.equal(roleOf("tasks.merge"), null);
  assert.equal(roleOf(undefined), null);
});

// -- the window's frame ----------------------------------------------------
//
// Settings is a dialog over the window, not a tab of the side panel (Shepherdr's
// own `openSettings()`): the page list, the level switch, and one row a setting
// on the right. What a page draws is a pure function of the service's answers, so
// these are the words and the choices a person reads.

/** The layout file the window draws from, parsed. */
const LAYOUT = JSON.parse(
  readFileSync(new URL("../layouts/shprd.json", import.meta.url), "utf8"),
);

/** The layout node called `id`, or null. */
function node(id, node_ = LAYOUT) {
  if (node_?.id === id) return node_;
  for (const child of node_?.children ?? []) {
    const found = node(id, child);
    if (found) return found;
  }
  return null;
}

test("the layout no longer carries a settings block for the panel to show", () => {
  const panel = node("panel-body");
  assert.ok(panel, "the side panel is still a stack");
  assert.deepEqual(
    panel.children.map((child) => child.id),
    ["files", "changes", "tasks"],
    "settings opens over the window, so it is not a stack the panel switches to",
  );
  assert.equal(node("settings"), null);
  // And the stack's own selection still names a child that is there.
  assert.ok(panel.children.some((child) => child.id === panel.active), panel.active);
});

test("the pages are the six shprd has, in the window's order, each with an icon", () => {
  assert.deepEqual(
    PAGES.map((page) => page.title),
    ["Agents", "Tasks", "Prompts", "Remote", "Updates", "Look"],
  );
  assert.equal(TITLE, "Settings");
  assert.deepEqual(
    PAGES.map((page) => page.icon),
    ["bot", "list-checks", "file-text", "globe", "zap", "monitor"],
  );
  for (const page of PAGES) {
    assert.ok(!page.soon, `${page.id} is a page, not a place held`);
    assert.ok(existsSync(fileURLToPath(new URL(`../mods/shprd-tabs/icons/${page.icon}.svg`, import.meta.url))), page.icon);
  }
  assert.equal(pageOf("remote").id, "remote");
  assert.equal(pageOf("nope").id, "agents");
  assert.equal(pageOf("tasks").id, "tasks");
});

test("a page a repository can own takes the level switch; the others say they cannot", () => {
  assert.equal(PAGES.find((page) => page.id === "agents").repo, true);
  assert.equal(PAGES.find((page) => page.id === "tasks").repo, true);
  assert.equal(Boolean(PAGES.find((page) => page.id === "prompts").repo), false);
  assert.equal(LEVEL.label, "Applies to");
  assert.match(LEVEL.one, /every repository/);
});

test("the level switch says what a write to each layer does", () => {
  assert.deepEqual(
    SCOPES.map((scope) => [scope.id, scope.word]),
    [
      ["you", "Everywhere"],
      ["repo", "This repo"],
    ],
  );
  assert.equal(forRepo("you"), false);
  assert.equal(forRepo("repo"), true);
  assert.equal(forRepo("nope"), false, "an unknown level writes the person's own file");
  assert.match(levelNote("you"), /your own settings/i);
  assert.match(levelNote("repo", "shop"), /only this repository \(shop\)/i);
  assert.match(levelNote("repo", null), /inherited from you/);
  assert.equal(scopeOf("repo").word, "This repo");
  assert.equal(CHANGED_HERE, "Set for this repository");
});

test("the Tasks page shows the workflow keys the settings API exposes", () => {
  const rows = workflowRows(SETTINGS);
  assert.deepEqual(
    rows.map((row) => row.key),
    WORKFLOW.map((row) => row.key),
  );
  // The three the task names, and the layers they came from, in the service's
  // own words.
  // No row asks when a task lands or how many rounds before the coordinator looks.
  assert.equal(rows.some((row) => row.key === "tasks.merge"), false);
  assert.equal(rows.some((row) => row.key === "tasks.review_rounds"), false);
  assert.equal(rows.some((row) => /When a task lands|Rounds before/.test(row.title)), false);
  const running = rows.find((row) => row.key === "tasks.max_running");
  assert.equal(running.value, 1);
  assert.equal(running.layer, "you");
  assert.equal(running.control, "stepper");
  assert.equal(rows.some((row) => row.key === "tasks.self_update"), false);
  // The engine-tuning timings are keys, not rows.
  assert.equal(rows.some((row) => row.key === "tasks.tick_secs"), false);
  assert.equal(rows.some((row) => row.key === "tasks.news_settle_secs"), false);
  const floor = rows.find((row) => row.key === "tasks.min_free_gb");
  assert.equal(floor.title, "Keep free on disk");
  assert.equal(floor.control, "stepper");
  assert.equal(floor.zero, "Off");
  assert.equal(rows.find((row) => row.key === "tasks.protected_paths").control, "box");
  const cache = rows.find((row) => row.key === "tasks.build_cache");
  assert.equal(cache.title, "Shared build cache");
  assert.equal(cache.control, "box");
  const prefix = rows.find((row) => row.key === "tasks.id_prefix");
  assert.ok(prefix.about.includes("WEB gives WEB-1"), prefix.about);
  assert.equal(rows.find((row) => row.key === "tasks.gh_user").about.includes("land.gh_user"), false);
  assert.equal(rows.find((row) => row.key === "tasks.proof").control, "switch");
  assert.equal(rows.find((row) => row.key === "tasks.proof").display, "On");
  assert.equal(rows.find((row) => row.key === "tasks.archive_namespace").control, "box");
  assert.equal(rows.find((row) => row.key === "tasks.archive_after").control, "segmented");
  assert.equal(rows.find((row) => row.key === "review.cross_vendor").value, true);
  // Every key the fixture answers is on the page, so no workflow setting is
  // reachable only from the command line.
  const shown = new Set(rows.map((row) => row.key));
  for (const row of SETTINGS.values) {
    if (HIDDEN.includes(row.key)) continue;
    if (row.key.startsWith("tasks.") || row.key === "review.cross_vendor") {
      assert.ok(shown.has(row.key), `${row.key} is on the page`);
    }
  }
});

test("a workflow key the service did not answer is a row, not a hole", () => {
  const rows = workflowRows({ values: [] });
  assert.equal(rows.length, WORKFLOW.length);
  for (const row of rows) {
    assert.equal(row.value, null, row.key);
    assert.equal(row.layer, UNSET_LAYER, row.key);
  }
  assert.equal(rows.find((row) => row.key === "tasks.start_notes").display, "not set");
});

test("a stepper never proposes a value the service would refuse", () => {
  for (const [key, [min, max]] of Object.entries(RANGE)) {
    assert.equal(stepped(min, -1, key), min, `${key} stays at its floor`);
    assert.equal(stepped(max, 1, key), max, `${key} stays under its ceiling`);
    assert.equal(stepped(min + 1, -1, key), min);
  }
  assert.deepEqual(RANGE["tasks.max_running"], [1, 10]);
  assert.deepEqual(RANGE["tasks.min_free_gb"], [0, 100000]);
  // A row's own bounds are the ones its stepper uses.
  const row = workflowRows(SETTINGS).find((entry) => entry.key === "tasks.max_running");
  assert.equal(stepped(row.value, 1, row.key), 2);
});

// -- the window itself -----------------------------------------------------

/**
 * A context the window's `init` can be given: no timers of its own, and a focus
 * handle that is only asked to take the keyboard.
 */
function context() {
  const after = [];
  return {
    cx: {
      // A clock that never runs out: `flush()`'s bound must not cut a test's
      // writes short, and nothing here needs a read to time out.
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

/** A window opened the way the footer opens it: `props().overlay` names it. */
function window_(props_ = {}) {
  herdr.reset();
  herdr.setProps({ overlay: "ov-1", ...props_ });
  const run = context();
  const view = new Settings();
  view.init(props_, run.cx);
  view.cx = run.cx;
  return { view, ...run };
}

/**
 * A window whose first look at the service is over, as it is in a test with no
 * service running: `init` starts a read, and the read's own failure must not
 * land in the middle of what a test is doing.
 */
async function settled(props_ = {}) {
  const opened = window_(props_);
  await new Promise((resolve) => setTimeout(resolve, 0));
  return opened;
}

/** A client that answers writes with what the service would, and records them. */
function client(reply = null, error = null) {
  const calls = [];
  const promptWrites = [];
  /** The words the service answers a prompt with, by id. */
  const texts = new Map([["worker", "shipped words"]]);
  return {
    calls,
    promptWrites,
    texts,
    putSetting: async (key, value, forRepo_) => {
      calls.push({ key, value, forRepo: forRepo_ });
      if (error) throw error;
      return reply ?? { outcome: "stored", settings: SETTINGS };
    },
    prompts: async () => PROMPTS,
    prompt: async (id) => ({
      id,
      text: texts.get(id) ?? "shipped words",
      state: "default",
      path: `/cfg/prompts/${id}.md`,
    }),
    resetPrompt: async (id) => ({ id, text: "shipped words", state: "default" }),
    putPrompt: async (id, text) => {
      promptWrites.push({ id, text });
      if (error) throw error;
      return { id, text, state: "edited", path: `/cfg/prompts/${id}.md` };
    },
    roster: async () => ROSTER,
    call: async () => SETTINGS,
  };
}

test("the window opens on the page it was asked for, and keeps to the ones it has", () => {
  assert.equal(window_({ page: "tasks" }).view.page, "tasks");
  assert.equal(window_({ page: "prompts" }).view.page, "prompts");
  assert.equal(window_({ page: "nope" }).view.page, "agents");
  assert.equal(window_({ page: "remote" }).view.page, "remote", "Remote is a page now");
  assert.equal(window_().view.scope, "you", "the person's own settings come first");
});

test("Esc closes what is open inside the window before it closes the window", async () => {
  const { view } = window_();
  view.renaming = "worker";
  await view.escape();
  assert.equal(view.renaming, null, "the first Esc leaves the name field");
  assert.deepEqual(herdr.CLOSED, [], "and leaves the window up");

  await view.escape();
  assert.deepEqual(herdr.CLOSED, ["ov-1"], "the next Esc closes the overlay it was given");

  // A prompt being edited is closed by Esc before the window is.
  const editing = window_({ page: "prompts" }).view;
  editing.prompt = { id: "worker", text: "mine", state: "edited", path: "/p/worker.md" };
  await editing.escape();
  assert.equal(editing.prompt, null);
  assert.deepEqual(herdr.CLOSED, []);
});

test("a write goes to the layer the level switch names", async () => {
  const { view } = await settled();
  view.settings = SETTINGS;
  view.client = client();
  await view.apply("tasks.max_running", 2);
  view.scope = "repo";
  await view.apply("tasks.max_running", 3);
  assert.deepEqual(view.client.calls, [
    { key: "tasks.max_running", value: 2, forRepo: false },
    { key: "tasks.max_running", value: 3, forRepo: true },
  ]);
  // Reset is the same write with nothing: the repository's value goes, and what
  // it inherits applies again.
  await view.apply("tasks.max_running", null);
  assert.deepEqual(view.client.calls[2], { key: "tasks.max_running", value: null, forRepo: true });
  assert.equal(view.saved.text, "Saved");
});

test("a refused write keeps the service's sentence, and writes nothing twice", async () => {
  const service = new ServiceError(
    "`roles.reviewer.agent` would be refused: worker role is anthropic, reviewer role is anthropic",
    { status: 409, code: "refused" },
  );
  const { view } = await settled();
  view.settings = SETTINGS;
  view.client = client(null, service);
  await view.apply("roles.reviewer.agent", "claude");
  assert.equal(view.refusal.key, "roles.reviewer.agent");
  assert.match(view.refusal.text, /both anthropic|worker role is anthropic/);
  assert.equal(view.refusal.text, reason(service), "the words are passed through, not summarised");
  assert.equal(view.writing, null, "the window is free to try another write");
});

test("opening the window again leaves one copy up: the old one is put away", async () => {
  herdr.reset();
  const first = openSettings({ page: "tasks" });
  assert.equal(herdr.OVERLAYS.length, 1, "one window");
  assert.equal(herdr.OVERLAYS[0].mod, "shprd-settings");
  assert.equal(settingsWindow().id, first);

  const again = openSettings();
  assert.deepEqual(herdr.CLOSED, [first], "a second ask puts the known copy away");
  assert.equal(herdr.OVERLAYS.length, 2);
  assert.equal(herdr.OVERLAYS[1].props.page, "tasks", "and opens it on the page it was on");
  assert.equal(settingsWindow().id, again);

  // A window that is gone — closed by the app, not by our own button — is
  // forgotten, and the next ask opens it again.
  settingsWindowClosed(again);
  assert.equal(settingsWindow(), null);
  openSettings();
  assert.equal(herdr.OVERLAYS.length, 3);
});

test("a window that stopped saying it is open is believed for a few minutes only", () => {
  herdr.reset();
  const id = openSettings();
  assert.equal(settingsWindow().id, id);
  // The record the dialog renews on every read is stamped: one older than half a
  // minute is a window that went away without saying so, and it does not shut the
  // settings out of the rest of the app's run.
  // It is renewed once a minute (each renewal repaints every mod, D45), so it is
  // believed for two and a half.
  herdr.setShared("shprd.settings.window", { id: "overlay-9", at: Date.now() - 151_000 });
  assert.equal(settingsWindow(), null);
  openSettings();
  assert.equal(herdr.OVERLAYS.length, 2);
});

test("SHP-2: a click opens Settings every time, whatever the record says", () => {
  herdr.reset();
  // Gone without telling, young record: still a click opens one.
  herdr.setShared("shprd.settings.window", { id: "ghost-1", page: null, at: Date.now() - 200 });
  const id = openSettings({ page: "tasks" });
  assert.equal(herdr.OVERLAYS.length, 1, "the click asked for a window");
  assert.notEqual(id, "ghost-1");
  assert.deepEqual(herdr.CLOSED, ["ghost-1"], "the dead copy was put away first");
  assert.equal(settingsWindow().id, id);
  // A live window (older record) is brought forward on its page, never ignored.
  herdr.setShared("shprd.settings.window", { id: "live-1", page: "prompts", at: Date.now() - 30_000 });
  const again = openSettings();
  assert.equal(herdr.OVERLAYS.length, 2);
  assert.equal(herdr.OVERLAYS[1].props.page, "prompts", "it keeps the page it was on");
  assert.notEqual(again, "live-1");
  assert.ok(herdr.CLOSED.includes("live-1"));
});

test("closing the window gives its place back at once", async () => {
  herdr.reset();
  herdr.setProps({ overlay: "ov-7" });
  const run = context();
  const view = new Settings();
  view.init({}, run.cx);
  view.cx = run.cx;
  assert.equal(settingsWindow().id, "ov-7");
  await view.dismiss();
  assert.equal(settingsWindow(), null, "a dismissal is not a window that is still up");
  assert.deepEqual(herdr.CLOSED, ["ov-7"]);
  // And the app's own last word does the same for a copy it takes away itself.
  const second = window_({ overlay: "ov-8" }).view;
  assert.equal(settingsWindow().id, "ov-8");
  await second.close(run.cx);
  assert.equal(settingsWindow(), null);
});

// -- leaving the prompt editor ---------------------------------------------

/** A window on the Prompts page with the worker prompt open in its editor. */
async function editing() {
  const { view } = await settled({ page: "prompts" });
  view.settings = SETTINGS;
  view.client = client();
  await view.openPrompt({ id: "worker" });
  return view;
}

test("Esc on the Prompts page saves the words typed since the last pause", async () => {
  // The defect the review found: Esc closed the editor and the pending autosave
  // was cancelled by the close, so the last keystrokes vanished.
  const view = await editing();
  view.editor.set_value("the person's own words");
  // What a keystroke does: the change handler, and the debounce armed behind it.
  view.editor.handlers.get("change")?.({}, view.cx);

  await view.escape();

  assert.deepEqual(
    view.client.promptWrites,
    [{ id: "worker", text: "the person's own words" }],
    "the words reached the service before the editor went",
  );
  assert.equal(view.prompt, null, "and the editor is closed afterwards");
  // The debounce that was armed must not store them a second time.
  assert.equal(view.client.promptWrites.length, 1);
});

test("Back saves the words and keeps the editor closed as the write lands", async () => {
  // The other defect: a save that answered after the list was asked for put the
  // editor back, so a first Back press looked like it had done nothing.
  const view = await editing();
  view.editor.set_value("mine, and worth keeping");
  await view.leavePrompt();
  assert.equal(view.prompt, null, "one press leaves the list showing");
  assert.deepEqual(view.client.promptWrites, [{ id: "worker", text: "mine, and worth keeping" }]);
});

test("a prompt the service refused keeps the editor, and the next Esc closes the window", async () => {
  // The words are still only in the box, so closing would lose them: the editor
  // stays with the service's reason. The second Esc closes, so a broken service
  // cannot trap a person in the editor.
  const service = new ServiceError("`prompts.worker` could not be stored: the disk is full", {
    status: 500,
    code: "io",
  });
  const view = await editing();
  view.client = client(null, service);
  view.editor.set_value("words that will not store");
  await view.escape();
  assert.equal(view.prompt?.id, "worker", "the editor stays, with the words in it");
  assert.match(view.refusal.text, /the disk is full/);
  assert.deepEqual(herdr.CLOSED, [], "and the window is still up");

  await view.escape();
  assert.deepEqual(herdr.CLOSED, ["ov-1"], "the second Esc closes the window");
});

test("closing the window stores the last words before it goes", async () => {
  const view = await editing();
  view.editor.set_value("the last thing typed");
  await view.dismiss();
  assert.deepEqual(view.client.promptWrites, [{ id: "worker", text: "the last thing typed" }]);
  assert.deepEqual(herdr.CLOSED, ["ov-1"]);
});

// -- the record a window keeps of itself -----------------------------------

test("a window whose service is down still renews its place", async () => {
  // The other defect the review found: the record was renewed only after a read
  // answered, so with `shprd serve` down it went stale and the footer's next click
  // stacked a second window.
  const { view } = await settled();
  assert.equal(settingsWindow().id, "ov-1");
  herdr.setShared("shprd.settings.window", { id: "ov-1", at: Date.now() - 61_000 });
  await view.refresh();
  assert.ok(Date.now() - settingsWindow().at < 1_000, "the failed read renewed it anyway");

  openSettings();
  assert.equal(herdr.OVERLAYS.length, 1, "a click opens one and puts the known copy away");
  assert.deepEqual(herdr.CLOSED, ["ov-1"]);
});

// -- words typed while the window cannot write -----------------------------
//
// The save paths used to give up when the window had no client (a transient read
// timeout drops it while the stale page stays drawn) or when another write was in
// flight, and the next re-read then replaced the box's text with the service's
// value: the person's words were gone, with no refusal and nothing to retry. Every
// change is now queued and written when the service answers, and a re-read leaves a
// changed box alone.

/** A window on the Tasks page with the notes boxes drawn (as rendering makes them). */
async function tasksWindow() {
  const { view } = await settled({ page: "tasks" });
  view.settings = SETTINGS;
  view.client = client();
  view.resetBoxes();
  return view;
}

test("a note typed while the window has no client is written once one answers", async () => {
  const view = await tasksWindow();
  const box = view.boxes.get("tasks.archive_namespace");
  assert.ok(box, "the notes box exists");
  box.state.set_value("read the README first");

  // The service went away under the page: `refresh()` drops the client on a
  // timeout and leaves the page as it was.
  view.client = null;
  await view.writeBox("tasks.archive_namespace");
  assert.deepEqual(view.client?.calls ?? [], [], "nothing could be written");
  assert.deepEqual(view.queue.map((write) => write.key), ["tasks.archive_namespace"], "the words wait their turn");

  // A re-read that finds the service again writes them, instead of replacing them
  // with the value the service still holds.
  const live = client();
  view.client = live;
  view.resetBoxes();
  assert.equal(view.boxes.get("tasks.archive_namespace").state.value(), "read the README first");
  await view.pump();
  assert.deepEqual(live.calls, [
    { key: "tasks.archive_namespace", value: "read the README first", forRepo: false },
  ]);
  assert.equal(view.boxes.get("tasks.archive_namespace").saved, "read the README first");
});

test("a note typed while another write is in flight is queued, not dropped", async () => {
  const view = await tasksWindow();
  let release = null;
  const held = new Promise((resolve) => {
    release = resolve;
  });
  const live = client();
  const putSetting = live.putSetting;
  let started = null;
  const began = new Promise((resolve) => {
    started = resolve;
  });
  live.putSetting = async (key, value, forRepo_) => {
    if (key !== "tasks.max_running") return putSetting(key, value, forRepo_);
    // A write that takes its time: the first one has begun but not answered.
    started();
    await held;
    return putSetting(key, value, forRepo_);
  };
  view.client = live;

  const first = view.apply("tasks.max_running", 2);
  await began;
  view.boxes.get("tasks.archive_namespace").state.set_value("second, and not lost");
  // Not awaited: a box writes through the queue, and the queue is busy until the
  // write in front of it lands.
  const second = view.writeBox("tasks.archive_namespace");
  assert.equal(view.writing, "tasks.max_running", "the first write is the one in flight");
  assert.equal(live.calls.length, 0, "and it has not answered yet");
  assert.deepEqual(
    view.queue.map((write) => write.key),
    ["tasks.archive_namespace"],
    "the note is queued, not dropped",
  );

  release();
  await first;
  await second;
  assert.deepEqual(
    live.calls.map((call) => `${call.key}=${call.value}`),
    ["tasks.max_running=2", "tasks.archive_namespace=second, and not lost"],
    "and goes out as soon as the first one lands",
  );
});

test("a re-read never replaces words the service does not have yet", async () => {
  const view = await tasksWindow();
  const box = view.boxes.get("tasks.archive_namespace");
  box.state.set_value("typed, not stored");
  // The service's answer has moved on for other keys, but this box's words are
  // still only in the box: the re-read must leave them, and queue them.
  view.client = null;
  view.resetBoxes();
  assert.equal(box.state.value(), "typed, not stored", "the words are still there");
  assert.deepEqual(view.queue.map((write) => write.key), ["tasks.archive_namespace"]);
  // A box the service owns and the person has not touched does take its value.
  const archive = view.boxes.get("tasks.base");
  assert.equal(archive.state.value(), "");
});

test("Esc on the Prompts page says so when the words could not be stored", async () => {
  const view = await editing();
  view.editor.set_value("words typed while the service was away");
  // The client is dropped, as one timed-out read does.
  view.client = null;
  await view.escape();
  assert.ok(view.prompt, "the editor stays with the words in it");
  assert.match(view.refusal.text, /did not answer/);
  assert.equal(view.editor.value(), "words typed while the service was away");
  // And the next Esc closes the window rather than trapping the person.
  await view.escape();
  assert.deepEqual(herdr.CLOSED, ["ov-1"]);
});

test("a write whose service is back writes the queue before the page is redrawn", async () => {
  const view = await tasksWindow();
  view.boxes.get("tasks.archive_namespace").state.set_value("say what you tested");
  view.client = null;
  await view.writeBox("tasks.archive_namespace");
  const live = client();
  view.client = live;
  // What a successful read does before it resets the boxes.
  if (view.queue.length > 0) view.pump();
  await view.pump();
  assert.deepEqual(live.calls, [
    { key: "tasks.archive_namespace", value: "say what you tested", forRepo: false },
  ]);
});

test("a second change is queued behind the first instead of being dropped", async () => {
  const { view } = await settled();
  view.settings = SETTINGS;
  const live = client();
  view.client = live;
  await Promise.all([view.apply("tasks.max_running", 2), view.apply("tasks.max_running", 3)]);
  assert.deepEqual(live.calls, [
    { key: "tasks.max_running", value: 2, forRepo: false },
    { key: "tasks.max_running", value: 3, forRepo: false },
  ]);
});

test("a restarted service does not throw the editor's words away", async () => {
  // `forget()` runs when `attach` sees a new id in service.json. A prompt is a file
  // in the config directory, so the words typed over it are not that run's to drop:
  // the editor stays, and the next read — from the service that is back — stores
  // them.
  const view = await editing();
  view.editor.set_value("words from the run that went away");
  view.forget();
  assert.equal(view.prompt?.id, "worker", "the editor stays with its words");
  // What a read that answers does with them (a unit test has no service for
  // `refresh()` to find, so it drives the same branch the read runs).
  const live = client();
  view.client = live;
  view.forget();
  await view.retryWrites();
  assert.deepEqual(live.promptWrites, [
    { id: "worker", text: "words from the run that went away" },
  ]);
});

test("a restarted service closes an editor with nothing typed in it", async () => {
  const view = await editing();
  view.forget();
  assert.equal(view.prompt, null, "nothing typed, nothing kept");
});

test("a refusal is the person's to read, not retried behind their back", async () => {
  const service = new ServiceError("`prompts.worker` could not be stored: read-only file", {
    status: 500,
    code: "io",
  });
  const view = await editing();
  view.client = client(null, service);
  view.editor.set_value("words the service refused");
  await view.escape();
  assert.ok(view.prompt, "the editor keeps them");
  assert.ok(view.client.promptWrites.length > 0, "leaving tried to store them");
  // The next read that answers must leave a refused prompt alone: only a transport
  // failure is the window's to retry behind the person.
  const live = client();
  view.client = live;
  await view.retryWrites();
  assert.equal(live.promptWrites.length, 0, "a refusal is not re-sent by a read");
});

// -- SHPR-22: the settings dialog completed -----------------------------------

test("review off hides what a review must fix, and the rounds are no row", () => {
  assert.equal(RANGE["tasks.review_rounds"], undefined);
  const off = { values: SETTINGS.values.map((row) => (row.key === "tasks.review_rounds" ? { ...row, value: 0 } : row)) };
  const rows = workflowRows(off);
  assert.equal(rows.some((row) => row.key === "tasks.review_rounds"), false);
  assert.equal(rows.some((row) => row.key === "tasks.must_fix"), false, "nothing is reviewed, so nothing must be fixed");
  const on = workflowRows(SETTINGS);
  assert.ok(on.some((row) => row.key === "tasks.must_fix"));
});

test("archive is a row of presets, and a value set by hand is still a segment", () => {
  assert.deepEqual(ARCHIVE_PRESETS.map(([value]) => value), [0, 1, 3, 7, 30]);
  const row = (value) =>
    workflowRows({ values: [{ key: "tasks.archive_after", value, source: "you" }] }).find((entry) => entry.key === "tasks.archive_after");
  assert.equal(row(7).display, "1 week");
  assert.equal(row(0).display, "Off");
  assert.deepEqual(row(7).choices.length, 5);
  const odd = row(12);
  assert.equal(odd.choices.at(-1)[0], 12);
  assert.equal(odd.display, "12 days");
});

test("the two notes are rows now that a brief carries them", () => {
  assert.deepEqual(HIDDEN, ["tasks.tick_secs", "tasks.news_settle_secs", "tasks.review_rounds"]);
  const rows = workflowRows(SETTINGS);
  for (const key of ["tasks.start_notes", "tasks.finish_notes"]) {
    const row = rows.find((entry) => entry.key === key);
    assert.ok(row, `${key} is drawn`);
    assert.equal(row.control, "box");
    assert.equal(row.kind, "notes");
  }
});

test("a branch pattern git would refuse is refused with a sentence", () => {
  assert.equal(branchProblem("task/{n}-{slug}"), null);
  assert.equal(branchProblem("feature/{slug}"), null);
  assert.equal(branchProblem(""), null, "empty means the default");
  assert.equal(branchProblem("{run}/{task}"), null);
  assert.match(branchProblem("task/{n}"), /{task} or {slug}/);
  assert.match(branchProblem("task/fixed"), /{task} or {slug}/);
  assert.match(branchProblem("{run}/x"), /{task} or {slug}/);
  assert.match(branchProblem("task/{id}"), /only {run}, {task}, {n} and {slug}/);
  assert.match(branchProblem("task/{slug} x"), /spaces/);
  assert.match(branchProblem("task//{slug}"), /\//);
  assert.match(branchProblem("task/{slug}.lock"), /\.lock/);
  assert.match(branchProblem("task/..{slug}"), /\.\./);
  assert.equal(boxProblem("tasks.base", "integration/m11"), null);
  assert.match(boxProblem("tasks.base", "bad name"), /spaces/);
  assert.equal(boxProblem("tasks.archive_namespace", "anything at all"), null);
});

test("a branch box never writes a name git would refuse", async () => {
  const view = await tasksWindow();
  const box = view.boxes.get("tasks.branch");
  box.state.set_value("task/fixed");
  await view.writeBox("tasks.branch");
  assert.deepEqual(view.client.calls, [], "nothing was sent");
  assert.equal(view.refusal.key, "tasks.branch");
  assert.match(view.refusal.text, /{task} or {slug}/);
  box.state.set_value("work/{n}-{slug}");
  await view.writeBox("tasks.branch");
  assert.deepEqual(view.client.calls, [{ key: "tasks.branch", value: "work/{n}-{slug}", forRepo: false }]);
});

test("Fast and Permissions are offered where the program has them", () => {
  const list = roles(SETTINGS, ROSTER);
  const worker = list.find((entry) => entry.id === "worker");
  const reviewer = list.find((entry) => entry.id === "reviewer");
  assert.equal(worker.fast, null, "pi has no fast mode, so no dead switch");
  assert.equal(reviewer.fast.key, "roles.reviewer.fast", "claude has one");
  assert.equal(reviewer.fast.value, false);
  assert.deepEqual(
    reviewer.perm.choices.map((choice) => choice.value),
    [null, "manual", "auto", "acceptEdits", "plan", "bypassPermissions"],
  );
  assert.match(reviewer.perm.display, /Ask/);
  assert.equal(worker.fallback, undefined, "no separate Fallback control: workers and reviewers hold lines");
  assert.equal(reviewer.fallback, undefined);
});

test("no Backup agent: its role is gone, and workers and reviewers hold a chain of lines", () => {
  assert.equal(roles(SETTINGS, ROSTER).find((entry) => entry.id === "backup"), undefined);
  assert.ok(!BUILTIN.includes("backup"));
  assert.ok(hasLines("worker") && hasLines("reviewer") && !hasLines("coordinator"));
  assert.match(CHAIN_NOTE, /first line is the default/);
  assert.equal(SELECT_HARNESS, "Select Harness");
  assert.equal(promptName("backup"), "Takeover");
});

test("a role's fast, permission and lines writes go to its own keys", async () => {
  const { view } = await settled();
  view.settings = SETTINGS;
  view.roster = ROSTER;
  view.client = client();
  await view.apply("roles.reviewer.fast", true);
  await view.apply("roles.reviewer.perm", "plan");
  await view.apply("roles.reviewer.fallback", ["codex"]);
  assert.deepEqual(view.client.calls, [
    { key: "roles.reviewer.fast", value: true, forRepo: false },
    { key: "roles.reviewer.perm", value: "plan", forRepo: false },
    { key: "roles.reviewer.fallback", value: ["codex"], forRepo: false },
  ]);
});

test("the remote page's words: a masked link, ages, devices and the tunnel", () => {
  assert.equal(maskLink("https://abc123.trycloudflare.com/x?k=secret"), "https://••••••.trycloudflare.com/••••");
  assert.ok(!maskLink("https://abc123.trycloudflare.com/x?k=secret").includes("secret"));
  assert.equal(maskLink("nonsense"), "••••••••");
  assert.equal(ago(100, 130), "just now");
  assert.equal(ago(100, 100 + 5 * 60), "5 min ago");
  assert.equal(ago(100, 100 + 3 * 3600), "3 h ago");
  assert.equal(ago(100, 100 + 2 * 86_400), "2 d ago");
  const rows = sessionRows(
    { sessions: [{ id: "a1", label: "Phone", last_seen: 90, remember: true }, { id: "b2", label: "Laptop", last_seen: 0, remember: false }], current: "b2" },
    100,
  );
  assert.deepEqual(rows.map((row) => [row.id, row.here, row.remembered]), [["a1", false, true], ["b2", true, false]]);
  const status = {
    on: false, starting: false, why: "cloudflared exited", password_set: false, default_provider: "tailscale",
    providers: [{ id: "tailscale", public_internet: false }, { id: "ngrok", public_internet: true }],
  };
  assert.equal(tunnelView(status).provider, "tailscale");
  assert.equal(tunnelView(status).needsPassword, false);
  const pub = tunnelView(status, "ngrok");
  assert.equal(pub.needsPassword, true);
  assert.match(pub.note, /Login password/);
  assert.equal(pub.why, "cloudflared exited");
  assert.equal(pub.word, "Off");
  const up = tunnelView({ ...status, on: true, link: "https://x.example/y", provider: "ngrok" });
  assert.equal(up.word, "On");
  assert.equal(up.link, "https://x.example/y");
  assert.equal(up.why, null);
});

test("the Remote providers list Default (local) first, then the rest alphabetically, and say when a password is needed", () => {
  const providers = [
    { id: "local", public_internet: false, needs_password: true },
    { id: "cloudflared", public_internet: true, needs_password: true },
    { id: "ngrok", public_internet: true, needs_password: true },
    { id: "tailscale", public_internet: false, needs_password: false },
    { id: "tunnl", public_internet: true, needs_password: true },
  ];
  const status = { on: false, starting: false, password_set: false, default_provider: "local", providers };
  const view = tunnelView(status);
  assert.equal(view.provider, "local");
  assert.deepEqual(view.providers.map((entry) => entry.word), ["Default (local)", "Cloudflared", "Ngrok", "Tailscale", "Tunnl"]);
  assert.equal(providerLabel("local"), "Default (local)");
  assert.equal(view.needsPassword, true);
  assert.match(view.note, /local network address, so a phone on the same network can use it/);
  assert.match(view.note, /needs a login password first/);
  const withPassword = tunnelView({ ...status, password_set: true });
  assert.equal(withPassword.needsPassword, false);
  assert.match(withPassword.note, /they still need the login password/);
  assert.equal(tunnelView({ ...status, password_set: true }, "tailscale").note, null);
});

/** A client for the Remote page: what each route answers, and every call made. */
function remoteClient(answers) {
  const calls = [];
  return {
    calls,
    putSetting: async () => ({ outcome: "stored", settings: SETTINGS }),
    call: async (method, path, options = {}) => {
      calls.push({ method, path, body: options.body ?? null });
      const answer = answers[`${method} ${path}`] ?? answers[path];
      if (answer instanceof Error) throw answer;
      return answer ?? null;
    },
    // The real client's `startTunnel` is this call plus the user key header.
    startTunnel(provider) {
      return this.call("POST", "/api/tunnels/start", { body: { provider } });
    },
  };
}

test("the Remote page reads the tunnel and the devices, and says when a route is missing", async () => {
  const { view } = await settled({ page: "remote" });
  view.client = remoteClient({
    "/api/tunnels": { on: false, starting: false, at: 1, password_set: true, default_provider: "tailscale", providers: [] },
    "/api/sessions": new ServiceError("not found", { status: 404 }),
  });
  await view.readRemote();
  assert.equal(view.tunnelRead.data.default_provider, "tailscale");
  assert.deepEqual(view.sessionRead, { unavailable: true });
});

test("Start and Stop go through the service, and its refusal is shown word for word", async () => {
  const { view } = await settled({ page: "remote" });
  const up = { on: true, starting: false, at: 2, password_set: true, default_provider: "tailscale", providers: [], link: "https://x.example", provider: "tailscale" };
  view.client = remoteClient({ "POST /api/tunnels/start": up, "POST /api/tunnels/stop": { ...up, on: false, link: undefined } });
  view.tunnelRead = { data: { ...up, on: false, providers: [{ id: "tailscale", public_internet: false }] } };
  view.provider = "tailscale";
  await view.tunnelCall("start");
  assert.deepEqual(view.client.calls[0], { method: "POST", path: "/api/tunnels/start", body: { provider: "tailscale" } });
  assert.equal(view.tunnelRead.data.on, true);
  assert.equal(view.remoteBusy, null);
  await view.tunnelCall("stop");
  assert.equal(view.client.calls[1].path, "/api/tunnels/stop");
  assert.equal(view.tunnelRead.data.on, false);
  const refusal = new ServiceError("a public tunnel needs a password", { status: 409, code: "refused" });
  view.client = remoteClient({ "POST /api/tunnels/start": refusal });
  await view.tunnelCall("start");
  assert.equal(view.refusal.text, reason(refusal));
});

test("Revoke ends one device and Log out all ends every one", async () => {
  const { view } = await settled({ page: "remote" });
  const list = { sessions: [{ id: "a1", label: "Phone" }, { id: "b2", label: "Laptop" }], current: "b2" };
  view.client = remoteClient({ "/api/sessions": list, "/api/tunnels": { on: false, providers: [] } });
  view.sessionRead = { data: list };
  await view.revokeSession("a1");
  assert.deepEqual(view.client.calls[0], { method: "DELETE", path: "/api/sessions/a1", body: null });
  view.client.calls.length = 0;
  await view.logoutAll();
  assert.deepEqual(
    view.client.calls.filter((call) => call.method === "DELETE").map((call) => call.path),
    ["/api/sessions/a1", "/api/sessions/b2"],
  );
  assert.equal(view.remoteBusy, null);
});

test("every page, Remote included, draws without throwing", async () => {
  for (const page of ["agents", "tasks", "prompts", "remote"]) {
    const { view } = await settled({ page });
    view.settings = SETTINGS;
    view.roster = ROSTER;
    view.prompts = PROMPTS;
    view.tunnelRead = { data: { on: true, starting: false, at: 1, password_set: true, default_provider: "tailscale", link: "https://x.example/y", provider: "tailscale", providers: [{ id: "tailscale", public_internet: false }] } };
    view.sessionRead = { data: { sessions: [{ id: "a1", label: "Phone", last_seen: 1, remember: true }], current: "a1" } };
    view.page = page;
    const t = herdr.theme();
    const colors = tone(t);
    assert.ok(view.nav(t, colors), `${page}: the page list`);
    assert.ok(view.pageBody(t, colors).length > 0, page);
    view.revealed = true;
    assert.ok(view.pageBody(t, colors).length > 0, `${page} with the link showing`);
  }
});

test("ND16: the password boxes are masked, and an unreadable file or a binding that cannot mask draws none", async () => {
  const { view } = await settled({ page: "remote" });
  assert.equal(view.canMask, true);
  for (const name of ["unlock", "current", "next", "again"]) assert.equal(view.pwBox(name).masked, true, name);
  const t = herdr.theme();
  const colors = tone(t);
  view.passwordRead = { data: { set: false, key: false, unreadable: true, path: "/x/web-auth.json" } };
  assert.ok(view.passwordSection(t, colors), "an unreadable file still draws");
  view.canMask = false;
  view.client = {};
  view.remoteBusy = null;
  view.passwordRead = { data: { set: true, key: true } };
  assert.ok(view.passwordSection(t, colors), "no masking draws the note");
  await view.passwordCall("set");
  assert.match(view.refusal.text, /cannot hide/);
});

// -- SHP-106: settings writes ---------------------------------------------------

test("D27: a prompt save during a reset waits for the reset and then ends", async () => {
  const view = await editing();
  let release;
  view.client.resetPrompt = () => new Promise((resolve) => (release = () => resolve({ id: "worker", text: "shipped words", state: "default" })));
  const reset = view.resetPrompt();
  const saving = view.savePrompt();
  await new Promise((resolve) => setTimeout(resolve, 5));
  release();
  await Promise.all([reset, saving]);
  assert.equal(view.writing, null);
});

test("D28: words the service refused are not sent again until they change", async () => {
  const service = new ServiceError("refused", { status: 409, code: "refused" });
  const { view } = await settled();
  view.settings = SETTINGS;
  view.client = client(null, service);
  const key = "roles.worker.title";
  view.boxOf(key, "").state.set_value("Bad");
  await view.writeBox(key);
  await view.writeBox(key);
  assert.equal(view.client.calls.length, 1, "one refusal, one write");
  view.boxes.get(key).state.set_value("Good");
  await view.writeBox(key);
  assert.equal(view.client.calls.length, 2, "changed words are sent");
});

test("D28: a role name is cut by code point, never inside an emoji", () => {
  const name = cleanTitle("😀".repeat(30));
  assert.equal(Array.from(name).length, 24);
  assert.doesNotMatch(name, /[\ud800-\udbff](?![\udc00-\udfff])/);
});

/** A real client whose `fetch` is `fetch_`, the way a mod builds one. */
function realClient(fetch_, wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms))) {
  return new Client(
    { base: "http://127.0.0.1:7788", dir: "/state/shprd", record: { port: 7788, id: "abc" }, token: "token-1" },
    { fetch: fetch_, wait },
  );
}

/**
 * Lets the client's shared deadline clock go idle. A real client here sleeps in
 * real time (up to one 500 ms tick after its last deadline); bun runs every test
 * file in one process, so a sleep left running would skew the clock-bound tests
 * of another file.
 */
async function settleClock() {
  while (pendingDeadlines() > 0) await new Promise((resolve) => setTimeout(resolve, 50));
  await new Promise((resolve) => setTimeout(resolve, 600));
}

/** A `fetch` answer carrying `body` as JSON. */
function answer(body, status = 200) {
  return { ok: status < 400, status, text: async () => JSON.stringify(body) };
}

test("D32: the client calls a refused connection on a write no answer, not a refusal", async () => {
  const refused = realClient(async () => {
    throw new TypeError("fetch failed");
  });
  await assert.rejects(
    () => refused.putSetting("tasks.max_running", 3),
    (err) => err instanceof ServiceError && err.code === "no-answer" && /check the row/.test(err.message),
  );
  // A PUT nothing answers runs out of time the same way (the write deadline, D3).
  const silent = realClient(() => new Promise(() => {}), async () => null);
  await assert.rejects(
    () => silent.putSetting("tasks.max_running", 3),
    (err) => err instanceof ServiceError && err.code === "no-answer",
  );
  // A refusal is still the service's own sentence and code.
  const no = realClient(async () => answer({ error: "no", code: "refused" }, 409));
  await assert.rejects(
    () => no.putSetting("tasks.max_running", 3),
    (err) => err instanceof ServiceError && err.code === "refused",
  );
  await settleClock();
});

test("D32: a service that goes away mid-switch leaves the rest queued, and undoes nothing", async () => {
  const sent = [];
  let up = true;
  const fetch_ = async (url, init) => {
    if (!up) throw new TypeError("fetch failed");
    sent.push(JSON.parse(init.body).key);
    // The first write lands; the service dies before the second.
    up = false;
    return answer({ outcome: "stored", settings: SETTINGS });
  };
  const { view } = await settled();
  view.settings = SETTINGS;
  view.client = realClient(fetch_);
  await view.applyBatch([
    { key: "roles.worker.agent", value: "codex" },
    { key: "roles.worker.model", value: "gpt" },
    { key: "roles.worker.effort", value: "high" },
  ]);
  assert.deepEqual(sent, ["roles.worker.agent"], "one write reached the service");
  assert.equal(view.client, null, "the dead client is dropped");
  assert.deepEqual(
    view.queue.map((write) => write.key),
    ["roles.worker.model", "roles.worker.effort"],
    "the rest of the switch waits for the service, in order",
  );
  assert.ok(view.queue.every((write) => !write.undo), "nothing is put back against a dead client");
  // The service is back: the read that gets an answer (refresh -> retryWrites)
  // sends the rest, and only the rest.
  up = true;
  view.client = realClient(async (url, init) => {
    sent.push(JSON.parse(init.body).key);
    return answer({ outcome: "stored", settings: SETTINGS });
  });
  await view.retryWrites();
  assert.deepEqual(sent, ["roles.worker.agent", "roles.worker.model", "roles.worker.effort"]);
  assert.deepEqual(view.queue, []);
  await settleClock();
});

test("D30: removing a role clears every key a layer holds for it, then the order", () => {
  const doc = {
    values: [
      { key: "roles.order", value: ["worker", "docs"], source: "you" },
      { key: "roles.docs.agent", value: "pi", source: "you" },
      { key: "roles.docs.title", value: "Docs", source: "repo_entry" },
      { key: "roles.worker.agent", value: "claude", source: "you" },
    ],
  };
  assert.deepEqual(removeRoleWrites(doc, "docs"), [
    { key: "roles.docs.agent", value: null, for_repo: false },
    { key: "roles.docs.title", value: null, for_repo: true },
    { key: "roles.order", value: ["worker"], for_repo: false },
  ]);
});

test("D30: a key set in both layers is cleared in both, and so is the order", () => {
  const doc = {
    values: [
      { key: "roles.order", value: ["worker", "docs"], source: "repo_entry", yours: ["worker", "docs", "x"] },
      { key: "roles.docs.agent", value: "claude", source: "repo_entry", yours: "pi" },
    ],
  };
  assert.deepEqual(removeRoleWrites(doc, "docs"), [
    { key: "roles.docs.agent", value: null, for_repo: true },
    { key: "roles.docs.agent", value: null, for_repo: false },
    { key: "roles.order", value: ["worker"], for_repo: true },
    { key: "roles.order", value: ["worker", "x"], for_repo: false },
  ]);
});

test("D33: closing with words the service did not take asks first", async () => {
  const { view } = await settled();
  view.settings = SETTINGS;
  view.client = null;
  view.queue.push({ key: "tasks.max_running", value: 2, for_repo: false, batch: 1 });
  await view.dismiss();
  assert.deepEqual(herdr.CLOSED, [], "the window stays up");
  assert.match(view.refusal.text, /not saved/);
  await view.dismiss();
  assert.deepEqual(herdr.CLOSED, ["ov-1"], "the next press closes");
});

test("a write to every repository that this repo overrides says so, in the switch's own words", async () => {
  const { view } = await settled();
  view.settings = SETTINGS;
  const overridden = {
    ...SETTINGS,
    values: [...SETTINGS.values.filter((row) => row.key !== "tasks.max_running"), { key: "tasks.max_running", value: 5, source: "repo_entry" }],
  };
  view.client = client({ outcome: "stored", settings: overridden });
  await view.apply("tasks.max_running", 2);
  assert.equal(view.refusal?.key, "tasks.max_running");
  assert.match(view.refusal.text, /this repo sets its own value/);
  assert.ok(view.refusal.text.includes(`“${LEVEL.label}” to “${scopeOf("repo").word}”`), view.refusal.text);
});

// -- SHP-125: Settings in a narrow pane ---------------------------------------------

test("the window keeps a narrow pane usable: the page list shrinks, rows wrap by word", () => {
  const src = readFileSync(fileURLToPath(new URL("../mods/shprd-settings/main.js", import.meta.url)), "utf8");
  const num = (name) => Number(new RegExp(`const ${name} = (\\d+);`).exec(src)?.[1]);
  assert.ok(num("NAV_MIN_W") < num("NAV_W"), "the page list can shrink to a rail");
  assert.ok(num("PAGE_MIN_W") >= 240, "the page keeps a readable column");
  assert.ok(num("TEXT_MIN_W") >= 120, "a row's words keep a floor, so the control wraps under them instead");
  assert.ok(src.includes(".min_w(PAGE_MIN_W)") && src.includes(".min_w(NAV_MIN_W)"));
  assert.equal((src.match(/\.flex_wrap\(\)/g) ?? []).length >= 2, true, "role rows and the generic row wrap");
});

// -- SHP-148: ND14 ND15 ND18 ----------------------------------------------------------

test("ND14: a read dropped for a write waits for the write instead of looping", async () => {
  const { view } = await settled();
  let reads = 0;
  view.refresh = async () => {
    reads += 1;
  };
  view.writing = "tasks.max_running";
  const cx = { sleep: (ms) => new Promise((resolve) => setTimeout(resolve, 1)) };
  view.readAfterWrite(cx);
  view.readAfterWrite(cx);
  await new Promise((resolve) => setTimeout(resolve, 30));
  assert.equal(reads, 0, "no read while the write is out");
  view.writing = null;
  await new Promise((resolve) => setTimeout(resolve, 30));
  assert.equal(reads, 1, "one read once it ended");
});

test("ND15: a verb with no service says so, and a page already read stays under a Reconnecting line", async () => {
  const { view } = await settled();
  view.client = null;
  view.failure = null;
  await view.tunnelCall("start");
  assert.notEqual(view.failure, null, "the press is answered with a word");
  view.settings = SETTINGS;
  view.failure = "No answer";
  record(true);
  const nodes = walk(view.render());
  record(false);
  assert.ok(nodes.some((node) => node.kids.some((kid) => typeof kid === "string" && /Reconnecting/.test(kid))), "the line is drawn");
  assert.ok(nodes.length > 60, "the page is still drawn");
});

test("ND15: a read that finds no service keeps the page already read", async () => {
  const { view, cx } = await settled();
  view.client = null;
  view.settings = SETTINGS;
  await view.readOnce(cx);
  assert.equal(view.settings, SETTINGS, "the page already read is not thrown away");
  assert.notEqual(view.failure, null, "the line says why");
});

test("ND18: a renamed role with trailing spaces is not unsaved once its cleaned name is stored", async () => {
  const { view } = await settled();
  view.settings = SETTINGS;
  const key = "roles.worker.title";
  view.boxes.set(key, { state: { value: () => "Builder  " }, saved: "Builder", gen: 0 });
  assert.equal(view.unsaved(), false);
  view.boxes.get(key).state.value = () => "Other";
  assert.equal(view.unsaved(), true);
});

test("ND18: words refused in This repo are sent again after a switch to Everywhere", async () => {
  const { view } = await settled();
  view.settings = SETTINGS;
  const key = "tasks.branch_prefix";
  const box = { state: { value: () => "x" }, saved: "y", gen: 0, refused: "repo:x" };
  view.boxes.set(key, box);
  view.client = client();
  view.scope = "you";
  await view.writeBox(key);
  assert.ok(view.client.calls.length > 0 || view.queue.length > 0, "the words were sent");
});

// -- SHP-148: ND7 ND17 ---------------------------------------------------------------

test("ND7: opening Settings while one is up opens it on the asked page; the window still honours a goto once", async () => {
  const { openSettings, settingsWindowOpened, settingsWindowClosed, SETTINGS_GOTO } = await import("../mods/lib/panel.js");
  const { view } = await settled();
  settingsWindowOpened("win-1", "agents");
  const id = openSettings({ page: "remote", focus: "password" });
  assert.notEqual(id, "win-1", "the old copy is put away and one opened on the asked page");
  assert.ok(herdr.CLOSED.includes("win-1"));
  assert.equal(herdr.OVERLAYS.at(-1).props.page, "remote");
  assert.equal(herdr.OVERLAYS.at(-1).props.focus, "password");
  herdr.setShared(SETTINGS_GOTO, { page: "remote", focus: "password", at: Date.now() + 5 });
  view.openedAt = 0;
  view.takeGoto();
  assert.equal(view.page, "remote");
  assert.equal(view.focusPassword, true);
  view.page = "agents";
  view.takeGoto();
  assert.equal(view.page, "agents", "the same stamp is not honoured twice");
  settingsWindowClosed(id);
});

test("ND7: the locked line says what is missing, from GET /api/password", async () => {
  const { lockedWords, WORDS } = await import("../mods/lib/accept.js");
  assert.equal(lockedWords({ data: { set: true, key: false } }), WORDS.lockedKey);
  assert.equal(lockedWords({ set: false, key: false }), WORDS.locked);
  assert.equal(lockedWords(null), WORDS.locked);
});

test("ND7: a press asked on open is taken after the first read, pressing nothing when the task is absent", () => {
  const src = readFileSync(fileURLToPath(new URL("../mods/shprd-accept/main.js", import.meta.url)), "utf8");
  const at = src.indexOf("if (this.pressOnOpen && !this.headCopy)");
  assert.ok(at > 0);
  const block = src.slice(at, at + 260);
  assert.ok(block.indexOf("this.pressOnOpen = null") < block.indexOf("if (this.selected())"), "consumed before it presses");
  assert.ok(block.includes("if (this.selected()) void this.verb(action)"), "presses only when the task is on the board");
});

test("ND17: a narrow pane keeps role rows, the restart line, the prompt row and the failure page usable", () => {
  const src = readFileSync(fileURLToPath(new URL("../mods/shprd-settings/main.js", import.meta.url)), "utf8");
  const failure = src.indexOf("Reconnecting");
  assert.ok(failure > 0);
  const restart = src.slice(src.indexOf("restartLine("), src.indexOf("restartLine(") + 1800);
  assert.ok(restart.includes(".flex_wrap()"), "the restart line wraps");
  assert.ok(/prompt\.path/.test(src) && /truncate\(\)[^\n]*prompt\.path/.test(src), "the prompt path truncates");
  assert.ok((src.match(/\.min_w\(PAGE_MIN_W\)/g) ?? []).length >= 2, "the failure branch keeps a floor too");
  assert.ok((src.match(/\.flex_wrap\(\)/g) ?? []).length >= 5, "role rows' right cluster, restart line and prompt row wrap");
});

// -- Look page ---------------------------------------------------------------

import { readFileSync as readLayoutFile } from "node:fs";
const shprdLayout = JSON.parse(readLayoutFile(new URL("../layouts/shprd.json", import.meta.url), "utf8"));

test("Look lists the layout's four options with the value the app answers", () => {
  const rows = lookRows(shprdLayout.options, { pane_gaps: "8", space_marks: "letters" });
  assert.deepEqual(rows.map((r) => r.key), ["pane_gaps", "sidebar_button", "space_marks", "helpers"]);
  const gaps = rows.find((r) => r.key === "pane_gaps");
  assert.deepEqual(gaps.choices.map(([v]) => v), ["off", "4", "8", "12"]);
  assert.equal(gaps.value, "8");
  assert.equal(rows.find((r) => r.key === "space_marks").value, "letters");
  // Nothing answered: the declared default shows.
  assert.equal(rows.find((r) => r.key === "helpers").value, "show");
  assert.equal(lookRows(undefined, {}).length, 0);
  assert.match(LOOK_NOTE, /also in Herdr's Settings › Look/);
});

test("a Look write goes to layouts.<layout> in settings.json and keeps every other key", async () => {
  const before = '{\n  "zoom": 1.0,\n  "layouts": { "shprd": { "helpers": "folded" }, "main": { "pane_gaps": "4" } }\n}\n';
  const out = JSON.parse(withLayoutOption(before, "shprd", "pane_gaps", "8"));
  assert.deepEqual(out.layouts.shprd, { helpers: "folded", pane_gaps: "8" });
  assert.deepEqual(out.layouts.main, { pane_gaps: "4" });
  assert.equal(out.zoom, 1);
  assert.deepEqual(JSON.parse(withLayoutOption(null, "shprd", "pane_gaps", "off")), { layouts: { shprd: { pane_gaps: "off" } } });
  assert.throws(() => withLayoutOption("[]", "shprd", "a", "b"));

  herdr.reset();
  const path = "/tmp/app/settings.json";
  herdr.putFile(path, before);
  await setLayoutOption({ path, read: herdr.readTextFile, write: herdr.writeTextFile }, "shprd", "pane_gaps", "12");
  assert.equal(herdr.WRITTEN.length, 1);
  assert.equal(herdr.WRITTEN[0].expected, before);
  assert.equal(JSON.parse(herdr.FILES.get(path)).layouts.shprd.pane_gaps, "12");
});

test("a stale snapshot is read again once, and a second refusal is thrown", async () => {
  herdr.reset();
  const path = "/tmp/app/settings.json";
  herdr.putFile(path, "{}");
  let calls = 0;
  const write = async (p, text, expected) => {
    calls += 1;
    if (calls === 1) throw new Error("stale");
    return herdr.writeTextFile(p, text, expected);
  };
  await setLayoutOption({ path, read: herdr.readTextFile, write }, "shprd", "helpers", "folded");
  assert.equal(calls, 2);
  await assert.rejects(setLayoutOption({ path, read: herdr.readTextFile, write: async () => { throw new Error("no"); } }, "shprd", "helpers", "show"), /no/);
});

test("SHP-236: Settings sends a folded program switch as one request", async () => {
  const { coordinatorSwitch, foldRepoSwitch } = await import("../mods/lib/settings.js");
  const onCodex = {
    values: [
      { key: "roles.coordinator.agent", value: "codex", source: "repo_entry" },
      { key: "roles.coordinator.model", value: "gpt-5.1-codex", source: "repo_entry" },
    ],
  };
  const roster = { programs: [{ id: "claude", name: "Claude", installed: true, models: [{ id: "opus" }] }, { id: "codex", name: "Codex", installed: true, models: [{ id: "gpt-5.1-codex" }] }] };
  const writes = coordinatorSwitch(onCodex, "claude", roster).writes;
  const planned = foldRepoSwitch(writes);
  assert.equal(planned.length, 1);
  assert.ok(planned[0].also?.length >= 1);
  const { view } = await settled();
  view.settings = onCodex;
  const bodies = [];
  view.client = realClient(async (url, init) => {
    bodies.push(JSON.parse(init.body));
    return answer({ outcome: "stored", settings: onCodex });
  });
  await view.applyBatch(writes, "repo");
  assert.equal(bodies.length, 1, "one request");
  assert.equal(bodies[0].key, planned[0].key);
  assert.deepEqual((bodies[0].also ?? []).map((w) => w.key), planned[0].also.map((w) => w.key), "the values travel with the program");
  await settleClock();
});

test("SHP-236: Settings puts back a folded switch as one request when a later write is refused", async () => {
  const doc = {
    values: [
      { key: "roles.coordinator.agent", value: "codex", source: "repo_entry" },
      { key: "roles.coordinator.model", value: "gpt-5.1-codex", source: "repo_entry" },
      { key: "roles.worker.agent", value: "codex", source: "you" },
    ],
  };
  const { view } = await settled();
  view.settings = doc;
  const bodies = [];
  view.client = realClient(async (url, init) => {
    const body = JSON.parse(init.body);
    bodies.push(body);
    if (body.key === "roles.worker.agent") return answer({ error: "no", code: "refused" }, 409);
    return answer({ outcome: "stored", settings: doc });
  });
  await view.applyBatch([
    { key: "roles.coordinator.agent", value: "claude", repo: true },
    { key: "roles.coordinator.model", value: null, repo: true },
    { key: "roles.worker.agent", value: "claude", repo: false },
  ]);
  assert.equal(bodies.length, 3, "fold, refused write, one undo");
  const undo = bodies[2];
  assert.equal(undo.key, "roles.coordinator.agent");
  assert.equal(undo.value, "codex");
  assert.deepEqual(undo.also.map((w) => [w.key, w.value]), [["roles.coordinator.model", "gpt-5.1-codex"]]);
  await settleClock();
});

test("SHP-236: Settings' own program switch (applySelection) sends the same single write as the tab menu", async () => {
  const { coordinatorSwitch, foldRepoSwitch, roleSelection } = await import("../mods/lib/settings.js");
  const onCodex = {
    values: [
      { key: "roles.coordinator.agent", value: "codex", source: "repo_entry" },
      { key: "roles.coordinator.model", value: "gpt-5.1-codex", source: "repo_entry" },
    ],
  };
  const roster = { programs: [{ id: "claude", name: "Claude", installed: true, models: [{ id: "opus" }] }, { id: "codex", name: "Codex", installed: true, models: [{ id: "gpt-5.1-codex" }] }] };
  const planned = foldRepoSwitch(coordinatorSwitch(onCodex, "claude", roster).writes);
  const { view } = await settled();
  view.settings = onCodex;
  view.roster = roster;
  view.scope = "repo";
  const bodies = [];
  view.client = realClient(async (url, init) => {
    bodies.push(JSON.parse(init.body));
    return answer({ outcome: "stored", settings: onCodex });
  });
  const before = roleSelection(onCodex, "coordinator");
  view.applySelection("coordinator", before, { ...before, agent: "claude", model: null, effort: null, fast: false, perm: null });
  await view.pump();
  assert.equal(bodies.length, 1, "one request");
  assert.equal(bodies[0].key, planned[0].key);
  assert.equal(bodies[0].value ?? null, planned[0].value ?? null);
  assert.deepEqual((bodies[0].also ?? []).map((w) => w.key), planned[0].also.map((w) => w.key));
  await settleClock();
});

// -- SHP-242: the Tunnel heading, the link card, Copy and the QR ---------------

const UP = {
  on: true, starting: false, at: 1000, password_set: true, default_provider: "cloudflared", provider: "cloudflared",
  version: "cloudflared version 2026.12.0 (built 2026-12-01-1200 UTC)", link: "https://abc.trycloudflare.com/x?k=secret",
  qr_svg: '<svg viewBox="0 0 10 10"><rect/><path fill="#000" d="M1 1h1v1H1V1M2 1h1v1H2V1M1 2h1v1H1V2"/></svg>',
  providers: [{ id: "cloudflared", public_internet: true }],
};

test("SHP-242: each state's pill and button", () => {
  const off = { ...UP, on: false, link: null };
  const cases = [
    [tunnelView(off), "off", "Off", "Start tunnel", false],
    [tunnelView(off, null, { busy: "start" }), "starting", "Starting…", "Starting…", true],
    [tunnelView({ ...off, starting: true }), "starting", "Starting…", "Starting…", true],
    [tunnelView(UP), "on", "On · cloudflared", "Stop tunnel", false],
    [tunnelView({ ...off, why: "cloudflared exited" }), "failed", "Failed", "Try again", false],
    [tunnelView(UP, null, { stale: { at: 1000 }, now: 1000 + 5 * 60 }), "stale", "Not checked · last seen 5 min ago", undefined, undefined],
  ];
  for (const [view, state, pill, label, disabled] of cases) {
    assert.equal(view.state, state);
    assert.equal(view.pill.word, pill);
    assert.equal(view.action?.label, label, state);
    assert.equal(view.action?.disabled, disabled, state);
  }
  assert.match(tunnelView({ ...off, starting: true }).wait, /Waiting for cloudflared to hand out a link\./);
  assert.equal(tunnelView({ ...off, why: "boom" }).why, "boom");
  assert.equal(tunnelView(UP, null, { stale: { at: 1 } }).dimmed, true);
  assert.equal(tunnelView(UP, null, { stale: { at: 1 } }).action, null, "stale: no start or stop, a Check again link instead");
  assert.equal(tunnelView({ ...UP, password_set: false }).noPassword, true);
  assert.equal(tunnelView(UP).noPassword, false);
});

test("SHP-242: the version line drops the provider's own name and the build stamp", () => {
  assert.equal(versionLine("cloudflared", UP.version, 1000, 1000 + 5 * 60), "cloudflared 2026.12.0 · started 5 min ago");
  assert.equal(tunnelView(UP, null, { now: 1000 + 120 }).versionLine, "cloudflared 2026.12.0 · started 2 min ago");
  for (const v of ["cloudflared", "cloudflared cloudflared", null, "cloudflared version cloudflared"]) {
    assert.ok(!/cloudflared cloudflared/.test(versionLine("cloudflared", v, 1, 2) ?? ""), String(v));
  }
});

test("SHP-242: the QR modules come out of qr_svg as boxes, with a row's neighbours joined", () => {
  assert.deepEqual(qrBoxes(UP.qr_svg), { size: 10, rects: [{ x: 1, y: 1, w: 2, h: 1 }, { x: 1, y: 2, w: 1, h: 1 }] });
  assert.equal(qrBoxes("<svg/>"), null);
});

async function remoteWindow() {
  const { view, after } = await settled({ page: "remote" });
  view.settings = SETTINGS;
  view.tunnelRead = { data: UP };
  view.takeTunnel({ data: UP });
  const copies = [];
  view.cx.write_to_clipboard = (text) => copies.push(text);
  const notes = [];
  view.cx.notify = () => notes.push(1);
  return { view, after, copies };
}

test("SHP-253: the state pill sits right after the word Tunnel, and the action alone is at the right", async () => {
  const { view } = await remoteWindow();
  const texts = (node) => (typeof node === "string" ? [node] : (node?.__node ?? node).kids.flatMap(texts));
  const states = [
    [UP, "On · cloudflared", "tunnel-stop"],
    [{ ...UP, on: false, link: null }, "Off", "tunnel-start"],
    [{ ...UP, on: false, link: null, why: "boom" }, "Failed", "tunnel-start"],
  ];
  for (const [data, word, action] of states) {
    view.tunnelRead = { data };
    record(true);
    const row = view.tunnelSection(view.theme?.() ?? {}, {}).__node.kids[0].__node;
    record(false);
    const order = row.kids.map((kid) => {
      const node = kid.__node ?? kid;
      return node.idv ?? texts(kid).join("");
    });
    assert.equal(order[0], "Tunnel", word);
    assert.equal(order[1], "tunnel-pill", word);
    assert.equal(order.at(-1), action, word);
    assert.ok(texts(row.kids[1]).join("").includes(word), word);
    assert.equal(order.length, 4, "heading, pill, spacer, action");
  }
});

test("SHP-242: Copy writes the whole link while it is still masked, and says Copied for 2 s", async () => {
  const { view, after, copies } = await remoteWindow();
  assert.equal(view.revealed, false);
  view.copyLink(UP.link);
  assert.deepEqual(copies, [UP.link]);
  assert.equal(view.revealed, false, "Copy does not reveal");
  assert.equal(view.copied, true);
  const timer = after.at(-1);
  assert.equal(timer.ms, COPIED_MS);
  timer.fn();
  assert.equal(view.copied, false);
});

test("SHP-242: the QR opens on its own click, never on Reveal, and hides after 60 s", async () => {
  const { view, after } = await remoteWindow();
  view.revealed = true;
  assert.equal(view.qrOpen, false, "Reveal does not open the QR");
  view.showQr();
  assert.equal(view.qrOpen, true);
  const timer = after.at(-1);
  assert.equal(timer.ms, QR_MS);
  assert.equal(QR_MS, 60_000);
  timer.fn();
  assert.equal(view.qrOpen, false);
  // A timer left over from an earlier open never closes a newer one.
  view.showQr();
  const first = after.at(-1);
  view.hideQr();
  view.showQr();
  first.fn();
  assert.equal(view.qrOpen, true);
  const t = herdr.theme();
  assert.ok(view.pageBody(t, tone(t)).length > 0, "the QR draws inside the card");
});

test("SHP-242: the QR and the link hide when the link changes, on Stop and when Settings closes", async () => {
  const { view } = await remoteWindow();
  view.revealed = true;
  view.showQr();
  view.takeTunnel({ data: { ...UP, link: "https://new.trycloudflare.com/y" } });
  assert.equal(view.qrOpen, false);
  assert.equal(view.revealed, false);
  assert.equal(view.linkChanged, true, "the card says: The link changed. Show it again.");
  view.showQr();
  assert.equal(view.linkChanged, false);
  view.client = remoteClient({ "POST /api/tunnels/stop": { ...UP, on: false, link: null, qr_svg: null } });
  await view.tunnelCall("stop");
  assert.equal(view.qrOpen, false, "Stop hides the QR");
  view.showQr();
  await view.close();
  assert.equal(view.qrOpen, false, "closing Settings hides the QR");
});

test("SHP-242: a failed read after a good one is shown as not checked, and the good link stays", async () => {
  const { view } = await remoteWindow();
  view.takeTunnel({ error: "service down" });
  assert.ok(view.tunnelStale);
  assert.equal(view.tunnelRead.data.link, UP.link);
  const t = herdr.theme();
  assert.ok(view.pageBody(t, tone(t)).length > 0);
  view.takeTunnel({ data: UP });
  assert.equal(view.tunnelStale, null);
});

// -- Updates ----------------------------------------------------------------

const NOW = 1_800_000_000;
const UPDATES = { installed: "0.1.0", latest: "0.2.0", available: true, notes_url: "https://github.com/jmvbambico/shprd/releases/tag/v0.2.0", checked_at_ms: (NOW - 300) * 1000, check_ok: true, auto: false, note: "Auto-update is off. Turn it on in Settings > Updates to upgrade by itself." };

test("the Updates page: a newer release, up to date, a failed check and no check yet", () => {
  const newer = updatesView(UPDATES, NOW);
  assert.equal(newer.headline, "shprd 0.2.0 is available");
  assert.equal(newer.checked, "Last checked 5 min ago");
  assert.equal(newer.whatsNew, UPDATES.notes_url);
  assert.equal(newer.installed, "0.1.0");
  assert.equal(newer.auto, false);

  const same = updatesView({ ...UPDATES, latest: "0.1.0", available: false, notes_url: undefined, note: undefined }, NOW);
  assert.equal(same.headline, "Up to date");
  assert.equal(same.whatsNew, null);

  const failed = updatesView({ installed: "0.1.0", available: false, checked_at_ms: (NOW - 7200) * 1000, check_ok: false, error: "GitHub could not be reached", auto: true }, NOW);
  assert.equal(failed.headline, "Could not check", "a failure is never Up to date");
  assert.equal(failed.checked, "Could not check 2 h ago");
  assert.equal(failed.error, "GitHub could not be reached");

  const fresh = updatesView({ installed: "0.1.0", available: false, auto: false }, NOW);
  assert.equal(fresh.headline, "Not checked yet");
  assert.equal(fresh.checked, "Not checked yet");
  assert.equal(updatesView(null), null);
});

test("the Updates page reads the service, Check now asks it, and the switch writes the person's own layer", async () => {
  const { view } = await settled({ page: "updates" });
  view.client = remoteClient({
    "/api/updates": UPDATES,
    "POST /api/updates/check": { ...UPDATES, checked_at_ms: NOW * 1000 },
  });
  await view.readUpdates();
  assert.equal(view.updatesRead.data.latest, "0.2.0");
  await view.checkUpdates();
  assert.deepEqual(view.client.calls.at(-1), { method: "POST", path: "/api/updates/check", body: {} });
  assert.equal(view.updatesRead.data.checked_at_ms, NOW * 1000);
  assert.equal(view.updatesBusy, false);

  // The switch is the person's own setting, whatever level another page was left on.
  const written = [];
  view.scope = "repo";
  view.client.putSetting = async (key, value, repo) => {
    written.push({ key, value, repo });
    return { outcome: "stored", settings: SETTINGS };
  };
  await view.setAutoUpdate(true);
  assert.deepEqual(written, [{ key: "updates.auto", value: true, repo: false }]);
});

test("the Updates page says when the service has no such route, and draws its three rows", async () => {
  const { view } = await settled({ page: "updates" });
  view.client = remoteClient({ "/api/updates": new ServiceError("not found", { status: 404 }) });
  await view.readUpdates();
  assert.deepEqual(view.updatesRead, { unavailable: true });

  view.settings = SETTINGS;
  view.updatesRead = { data: UPDATES };
  record(true);
  const nodes = walk(view.render());
  record(false);
  const words = nodes.flatMap((node) => node.kids.filter((kid) => typeof kid === "string"));
  for (const expected of ["Updates", "Installed version", "0.1.0", "shprd 0.2.0 is available", "What's new", "Check now", "Auto-update", AUTO_UPDATE_ABOUT]) {
    assert.ok(words.includes(expected), `${expected} is drawn: ${words.join(" | ")}`);
  }
});

test("SHP-265: Reveal, Copy and Show QR are icon buttons with their old word as tooltip, and keep their actions", async () => {
  const { view, copies } = await remoteWindow();
  const t = herdr.theme();
  const card = () => {
    record(true);
    const el = view.linkCard(t, {}, tunnelView(UP));
    record(false);
    return walk(el);
  };
  const by = (id) => card().find((node) => node.idv === id);
  assert.equal(by("tunnel-reveal").tip, "Reveal");
  assert.equal(by("tunnel-copy").tip, "Copy");
  assert.equal(by("tunnel-qr").tip, "Show QR");
  by("tunnel-reveal").click({}, view.cx);
  assert.equal(view.revealed, true);
  assert.equal(view.qrOpen, false, "Reveal does not open the QR");
  assert.equal(by("tunnel-reveal").tip, "Hide");
  view.revealed = false;
  by("tunnel-copy").click({}, view.cx);
  assert.deepEqual(copies, [UP.link], "Copy works while masked");
  assert.equal(by("tunnel-copy").tip, "Copied");
  by("tunnel-qr").click({}, view.cx);
  assert.equal(view.qrOpen, true);
  assert.equal(by("tunnel-qr").tip, "Hide QR");
  assert.ok(!card().some((n) => n.idv === "tunnel-stop"), "Stop stays a text button outside the card");
});
