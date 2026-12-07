// SHP-301: choosing a model under another program's tab switches the program too,
// with an access mode that program offers, in one save, for every role and line.
//
//   node --import ./test/boot.mjs --test test/program-switch.test.mjs

import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import {
  chooseModel,
  fitSelection,
  lineLabel,
  lineWritesIn,
  menusOf,
  pickRefusal,
  everywhereView,
  repoNote,
  modelRows,
  planRoleWrites,
  roleSelection,
  withLine,
  workerLines,
} from "../mods/lib/settings.js";

const fixture = (name) => JSON.parse(readFileSync(new URL(`./fixtures/${name}`, import.meta.url), "utf8"));

// What the harness tables say (`[permissions] readonly` and `[permissions.across]`).
const READONLY = { claude: "plan", codex: "read-only", pi: "read-only", antigravity: "plan" };
const ACROSS = {
  codex: { "claude:plan": "read-only", "claude:auto": "auto" },
  claude: { "codex:read-only": "plan", "codex:auto": "auto" },
  antigravity: { "codex:read-only": "plan", "claude:plan": "plan", "claude:acceptEdits": "accept-edits" },
};
const ROSTER = fixture("roster.json");
ROSTER.programs.unshift(fixture("antigravity-program.json"));
for (const program of ROSTER.programs) {
  if (READONLY[program.id]) program.readonly_permission = READONLY[program.id];
  program.permission_across = ACROSS[program.id] ?? {};
}
const IDS = ROSTER.programs.map((program) => program.id);
const menus = menusOf(ROSTER);
const program = (id) => ROSTER.programs.find((entry) => entry.id === id);
const modelOf = (id) => {
  const listed = program(id).models[0]?.id;
  return listed ?? (id === "pi" ? "Command Code/z-ai/glm-5.3-flash" : "gpt-6-luna");
};

/** A settings document with `role` on `agent`, as the service answers it. */
function documentOf(role, line, extra = []) {
  const values = [
    { key: `roles.${role}.kind`, value: role === "reviewer" ? "reviewer" : "worker", source: "built_in" },
    { key: `roles.${role}.readonly`, value: role === "reviewer", source: "built_in" },
    { key: `roles.${role}.agent`, value: line.agent, source: "you" },
    ...(line.model ? [{ key: `roles.${role}.model`, value: line.model, source: "you" }] : []),
    ...(line.perm ? [{ key: `roles.${role}.perm`, value: line.perm, source: "you" }] : []),
    ...extra,
  ];
  return { values, problems: [] };
}

const put = (writes, key) => writes.filter((write) => write.key === key);

test("a model of another program writes that program first, then its model and a mode it offers, in every pair and role", () => {
  let pairs = 0;
  for (const roleId of ["coordinator", "worker", "reviewer", "docs"]) {
    for (const from of IDS) {
      for (const to of IDS) {
        if (from === to) continue;
        const perm = program(from).permissions.find((mode) => mode.id === READONLY[from])?.id ?? null;
        const before = { agent: from, model: modelOf(from), effort: null, fast: false, perm };
        const doc = documentOf(roleId, before);
        const picked = chooseModel(menus, before, to, modelOf(to));
        const after = fitSelection(doc, ROSTER, roleId, before, picked);
        const offers = program(to).permissions.map((mode) => mode.id);
        assert.ok(after.perm === null || offers.includes(after.perm), `${from}→${to}: ${after.perm} is not ${to}'s`);
        if (roleId === "reviewer" && READONLY[to] && perm) assert.equal(after.perm, READONLY[to], `${from}→${to} reviewer reads only`);
        const { writes } = planRoleWrites(doc, roleId, before, after, "you", ROSTER);
        const keys = writes.map((write) => write.key);
        assert.ok(keys.indexOf(`roles.${roleId}.agent`) >= 0, `${from}→${to} writes the program`);
        assert.equal(put(writes, `roles.${roleId}.agent`)[0].value, to);
        const model = writes.filter((write) => write.key === `roles.${roleId}.model` && write.value === modelOf(to));
        assert.equal(model.length, 1, `${from}→${to} writes the model`);
        assert.ok(keys.indexOf(`roles.${roleId}.agent`) < writes.indexOf(model[0]), "the program goes in before its model");
        pairs += 1;
      }
    }
  }
  assert.equal(pairs, 4 * 6 * 5);
});

test("pi → codex on the reviewer: the line holds codex, its model and read-only, and the old Pi line goes", () => {
  const before = { agent: "pi", model: null, effort: null, fast: false, perm: "read-only" };
  const doc = documentOf("reviewer", before, [
    { key: "roles.reviewer.agents", value: ["pi|Command Code/z-ai/glm-5.3-flash|||read-only"], source: "you" },
  ]);
  const picked = chooseModel(menus, workerLines(doc, "reviewer")[0], "codex", "gpt-6-luna");
  const lines = withLine(workerLines(doc, "reviewer"), 0, fitSelection(doc, ROSTER, "reviewer", workerLines(doc, "reviewer")[0], picked));
  const { writes } = lineWritesIn(doc, "reviewer", lines, false, ROSTER);
  const value = (key) => put(writes, key).at(-1)?.value;
  assert.equal(value("roles.reviewer.agent"), "codex");
  assert.equal(value("roles.reviewer.model"), "gpt-6-luna");
  assert.equal(value("roles.reviewer.perm"), "read-only");
  assert.deepEqual(value("roles.reviewer.agents"), []);
  assert.ok(writes.findIndex((w) => w.key === "roles.reviewer.agent") < writes.findIndex((w) => w.key === "roles.reviewer.model"));
});

test("codex → pi keeps the provider in the model, and drops what pi does not take", () => {
  const before = { agent: "codex", model: "gpt-6-luna", effort: "high", fast: true, perm: "auto" };
  const doc = documentOf("worker", before);
  const model = "Command Code/z-ai/glm-5.3-flash";
  const after = fitSelection(doc, ROSTER, "worker", before, chooseModel(menus, before, "pi", model));
  assert.equal(after.agent, "pi");
  assert.equal(after.model, model);
  assert.equal(after.fast, false);
  assert.ok([null, "default", "read-only"].includes(after.perm));
  assert.notEqual(after.perm, "auto");
});

test("claude → antigravity maps plan to its own plan and a reviewer's read-only to its plan mode", () => {
  const before = { agent: "claude", model: "opus", effort: "high", fast: false, perm: "plan" };
  const doc = documentOf("reviewer", before);
  const after = fitSelection(doc, ROSTER, "reviewer", before, chooseModel(menus, before, "antigravity", modelOf("antigravity")));
  assert.equal(after.perm, "plan");
  assert.equal(after.effort, "high", "a level the program takes stays");
  const dropped = fitSelection(doc, ROSTER, "reviewer", { ...before, effort: "ultra", fast: true }, chooseModel(menus, { ...before, effort: "ultra", fast: true }, "antigravity", modelOf("antigravity")));
  assert.equal(dropped.effort, null, "a level it does not take goes");
  assert.equal(dropped.fast, false, "antigravity has no fast mode");
  const worker = fitSelection(documentOf("worker", before), ROSTER, "worker", { ...before, perm: "acceptEdits" }, chooseModel(menus, { ...before, perm: "acceptEdits" }, "antigravity", modelOf("antigravity")));
  assert.equal(worker.perm, "accept-edits");
});

test("a backup line switches program on its own, and the first line is not touched", () => {
  const doc = documentOf("worker", { agent: "claude", model: "opus", perm: null }, [
    { key: "roles.worker.agents", value: ["codex|gpt-6-luna|||auto"], source: "you" },
  ]);
  const lines = workerLines(doc, "worker");
  const next = fitSelection(doc, ROSTER, "worker", lines[1], chooseModel(menus, lines[1], "pi", "Command Code/z-ai/glm-5.3-flash"));
  const { writes } = lineWritesIn(doc, "worker", withLine(lines, 1, next), false, ROSTER);
  assert.deepEqual(writes.map((write) => write.key), ["roles.worker.agents"]);
  assert.deepEqual(writes[0].value, [`pi|Command Code/z-ai/glm-5.3-flash|||${next.perm ?? ""}`]);
});

test("an Everywhere pick never writes the repository layer, and the repository's program is shown as a note", () => {
  const before = { agent: "pi", model: null, effort: null, fast: false, perm: null };
  const doc = documentOf("reviewer", before);
  // This repository holds the worker on purpose; Everywhere holds Pi for it.
  doc.values.push(
    { key: "roles.worker.agent", value: "claude", source: "repo_entry", yours: "pi" },
    { key: "roles.worker.model", value: "sonnet", source: "repo_entry", yours: "Command Code/deepseek/deepseek-v4.1-flash" },
    { key: "roles.worker.title", value: "Worker (s)", source: "built_in" },
  );
  const view = everywhereView(doc);
  assert.equal(roleSelection(view, "worker").agent, "pi", "Everywhere shows the person's own value");
  assert.equal(repoNote(doc, ROSTER, "worker", "Worker (s)"), "This repository uses Claude Code · Sonnet 5.5 for workers");
  assert.equal(repoNote(doc, ROSTER, "reviewer", "Reviewer (s)"), null);
  const after = fitSelection(view, ROSTER, "reviewer", before, chooseModel(menus, before, "codex", "gpt-6-luna"));
  const everywhere = planRoleWrites(view, "reviewer", before, after, "you", ROSTER).writes;
  assert.ok(everywhere.every((write) => write.repo !== true), "no write goes to the repository");
  // Picking a program for the worker at Everywhere touches Everywhere only, though the repository overrides it.
  const w = roleSelection(view, "worker");
  const next = fitSelection(view, ROSTER, "worker", w, chooseModel(menus, w, "codex", "gpt-6-luna"));
  const lines = lineWritesIn(view, "worker", withLine(workerLines(view, "worker"), 0, next), false, ROSTER).writes;
  assert.ok(lines.length > 0 && lines.every((write) => write.repo !== true), "no repository write for a line either");
});

test("a refusal names what was picked in words, not pi/<provider>", () => {
  const words = pickRefusal(
    "`roles.reviewer.model` would be refused: role `reviewer` names the model `pi/gpt-6-luna`: `pi` needs a provider: write `pi/<provider>/gpt-6-luna`",
    "Codex · GPT-6 Luna",
    "reviewer",
  );
  assert.equal(words, "Codex · GPT-6 Luna can't be used as reviewer: pi needs a provider; pick one of its listed models.");
  assert.ok(!words.includes("pi/"));
  assert.equal(lineLabel(menus, { agent: "codex", model: null, effort: null }, ROSTER).includes("Codex"), true);
});
