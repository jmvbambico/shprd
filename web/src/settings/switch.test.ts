// SHP-301: a model picked under another program's tab switches the program too,
// with an access mode that program offers, in one save, for every role and line.
// The Everywhere scope is judged on its own and never writes the repository's layer.

import { describe, expect, it } from "vitest";

import type { ProgramDto, RosterDto, SettingsDto } from "../gen";
import {
  chooseModel,
  everywhereView,
  fitSelection,
  foldSwitch,
  lineWrites,
  menusOf,
  modelRows,
  pickRefusal,
  repoNote,
  roleSelection,
  switchWrites,
  withLine,
  workerLines,
} from "./menu";
import { ROSTER, row, settings } from "./testkit";

const base = ROSTER.programs[0]!;
const MODES: Record<string, string[]> = {
  claude: ["manual", "auto", "acceptEdits", "plan", "bypassPermissions"],
  codex: ["read-only", "auto", "full"],
  pi: ["default", "read-only"],
  opencode: ["ask", "auto"],
  kilo: ["ask", "auto"],
  antigravity: ["plan", "accept-edits", "auto", "sandbox", "full"],
};
const READONLY: Record<string, string> = { claude: "plan", codex: "read-only", pi: "read-only", antigravity: "plan" };
const ACROSS: Record<string, Record<string, string>> = {
  codex: { "claude:plan": "read-only", "claude:auto": "auto" },
  claude: { "codex:read-only": "plan", "codex:auto": "auto" },
  antigravity: { "codex:read-only": "plan", "claude:plan": "plan", "claude:acceptEdits": "accept-edits" },
};
function program(id: string): ProgramDto {
  const listed = id === "pi" || id === "kilo" || id === "opencode" ? [] : [{ id: `${id}-m`, name: `${id} model`, efforts: ["low", "high"], fast: id === "claude" }];
  return {
    ...base,
    id,
    name: id[0]!.toUpperCase() + id.slice(1),
    installed: true,
    vendor: id === "pi" ? "pi" : id,
    needs_provider: id === "pi",
    multi_model: id === "pi",
    models: listed,
    efforts: ["low", "high"],
    fast: id === "claude",
    permissions: MODES[id]!.map((mode) => ({ id: mode, label: mode })),
    default_permission: MODES[id]![0]!,
    readonly_permission: READONLY[id],
    permission_across: ACROSS[id],
  };
}
const IDS = Object.keys(MODES);
const roster: RosterDto = { ...ROSTER, programs: IDS.map(program) };
const menus = menusOf(roster);
const modelOf = (id: string) => program(id).models[0]?.id ?? (id === "pi" ? "Command Code/z-ai/glm-5.3-flash" : "typed-id");

function documentOf(role: string, line: { agent: string; model: string | null; perm: string | null }, extra: SettingsDto["values"] = []): SettingsDto {
  const kind = role === "reviewer" ? "reviewer" : role === "coordinator" ? "coordinator" : "worker";
  return settings([
    row(`roles.${role}.kind`, kind),
    row(`roles.${role}.readonly`, role === "reviewer"),
    row(`roles.${role}.agent`, line.agent, "you"),
    ...(line.model ? [row(`roles.${role}.model`, line.model, "you")] : []),
    ...(line.perm ? [row(`roles.${role}.perm`, line.perm, "you")] : []),
    ...extra,
  ]);
}

describe("switching the program with the model", () => {
  it("every pair among the six programs, for the orchestrator, a worker, a reviewer and a custom role, writes the program before its model and a mode it offers", () => {
    let pairs = 0;
    for (const role of ["coordinator", "worker", "reviewer", "docs"]) {
      for (const from of IDS) {
        for (const to of IDS) {
          if (from === to) {
            continue;
          }
          const perm = READONLY[from] ?? null;
          const before = { agent: from, model: modelOf(from), effort: null, fast: false, perm };
          const doc = documentOf(role, before);
          const next = fitSelection(doc, roster, role, before, chooseModel(menus, before, to, modelOf(to)));
          expect(next.perm === null || MODES[to]!.includes(next.perm), `${from}→${to} mode ${next.perm}`).toBe(true);
          if (role === "reviewer" && perm && READONLY[to]) {
            expect(next.perm, `${from}→${to}`).toBe(READONLY[to]);
          }
          const writes = switchWrites(doc, roster, role, before, next, false);
          const keys = writes.map((w) => w.key);
          expect(writes.find((w) => w.key === `roles.${role}.agent`)?.value).toBe(to);
          const model = writes.findIndex((w) => w.key === `roles.${role}.model` && w.value === modelOf(to));
          expect(model).toBeGreaterThan(keys.indexOf(`roles.${role}.agent`));
          pairs += 1;
        }
      }
    }
    expect(pairs).toBe(4 * 6 * 5);
  });

  it("every pair also switches a backup line on its own, leaving the first line untouched", () => {
    for (const from of IDS) {
      for (const to of IDS) {
        if (from === to || to === "claude" || from === "claude") {
          continue;
        }
        const doc = documentOf("worker", { agent: "claude", model: "claude-m", perm: null }, [
          row("roles.worker.agents", [`${from}|${modelOf(from)}|||`], "you"),
        ]);
        const lines = workerLines(doc, "worker");
        const next = fitSelection(doc, roster, "worker", lines[1]!, chooseModel(menus, lines[1]!, to, modelOf(to)), true);
        const writes = lineWrites(doc, "worker", withLine(lines, 1, next), roster, false);
        expect(writes.map((w) => w.key), `${from}→${to}`).toEqual(["roles.worker.agents"]);
        expect((writes[0]!.value as string[])[0]!.startsWith(`${to}|${modelOf(to)}|`)).toBe(true);
      }
    }
  });

  it("pi → codex on the reviewer writes the program, the model and read-only, program first, and the old Pi line goes", () => {
    const doc = reviewer("pi", [row("roles.reviewer.perm", "read-only", "you"), row("roles.reviewer.agents", ["pi|Command Code/z-ai/glm-5.3-flash|||read-only"], "you")]);
    const [line] = workerLines(doc, "reviewer");
    const next = fitSelection(doc, roster, "reviewer", line!, chooseModel(menus, line!, "codex", "gpt-6-luna"));
    expect(next).toMatchObject({ agent: "codex", model: "gpt-6-luna", perm: "read-only" });
    const writes = lineWrites(doc, "reviewer", withLine(workerLines(doc, "reviewer"), 0, next), roster, false);
    const keys = writes.map((w) => w.key);
    expect(keys.indexOf("roles.reviewer.agent")).toBeLessThan(keys.indexOf("roles.reviewer.model"));
    expect(writes.find((w) => w.key === "roles.reviewer.agents")?.value).toEqual([]);
  });

  it("codex → pi keeps the provider model and drops effort and speed pi does not take", () => {
    const before = { agent: "codex", model: "codex-m", effort: "high", fast: true, perm: "auto" };
    const next = fitSelection(documentOf("worker", before), roster, "worker", before, chooseModel(menus, before, "pi", "Command Code/z-ai/glm-5.3-flash"));
    expect(next).toMatchObject({ agent: "pi", model: "Command Code/z-ai/glm-5.3-flash", fast: false });
    expect(["default", "read-only", null]).toContain(next.perm);
  });

  it("claude's plan becomes codex's read-only through the across table", () => {
    const before = { agent: "claude", model: null, effort: null, fast: false, perm: "plan" };
    expect(fitSelection(settings(), roster, "worker", before, chooseModel(menus, before, "codex", "codex-m")).perm).toBe("read-only");
  });

  it("a typed id is offered for Codex too while the tab says Pi, so Codex's model is never sent to Pi", () => {
    expect(modelRows(menus, "pi", "gpt-6-luna").map((r) => [r.agent, r.typed])).toEqual([
      ["pi", true],
      ["opencode", true],
      ["kilo", true],
    ]);
    const typedForCodex = modelRows(menus, "codex", "gpt-6-luna").map((r) => r.agent);
    expect(typedForCodex[0]).toBe("codex");
  });
});

describe("the Everywhere scope", () => {
  function withRepoWorker(): SettingsDto {
    const doc = reviewer("pi");
    doc.values = doc.values.filter((v) => v.key !== "roles.worker.agent" && v.key !== "roles.worker.model");
    doc.values.push(
      { key: "roles.worker.agent", value: "claude", source: "repo_entry", yours: "pi" },
      { key: "roles.worker.model", value: "sonnet", source: "repo_entry", yours: "Command Code/deepseek/deepseek-v4.1-flash" },
    );
    return doc;
  }

  it("shows the person's own value and a one-line note for what this repository uses", () => {
    const doc = withRepoWorker();
    expect(roleSelection(everywhereView(doc), "worker").agent).toBe("pi");
    expect(repoNote(doc, roster, "worker", "Worker (s)")).toBe("This repository uses Claude · sonnet for workers");
    expect(repoNote(doc, roster, "reviewer", "Reviewer (s)")).toBeNull();
  });

  it("an Everywhere pick writes nothing to the repository's layer", () => {
    const doc = everywhereView(withRepoWorker())!;
    const before = roleSelection(doc, "worker");
    const next = fitSelection(doc, roster, "worker", before, chooseModel(menus, before, "codex", "codex-m"));
    const writes = [...foldSwitch(switchWrites(doc, roster, "worker", before, next, false)), ...lineWrites(doc, "worker", [next], roster, false)];
    expect(writes.length).toBeGreaterThan(0);
    expect(JSON.stringify(writes)).not.toContain('"repo":true');
    expect(writes.every((w) => !("repo" in w))).toBe(true);
  });
});

describe("a refusal's words", () => {
  it("names what was picked, never pi/<provider>", () => {
    const text = pickRefusal(
      "`roles.reviewer.model` would be refused: role `reviewer` names the model `pi/gpt-6-luna`: `pi` needs a provider: write `pi/<provider>/gpt-6-luna`",
      "Codex · GPT-6 Luna",
      "reviewer",
    );
    expect(text).toBe("Codex · GPT-6 Luna can't be used as reviewer: pi needs a provider; pick one of its listed models.");
  });
});

function reviewer(agent: string, extra: SettingsDto["values"] = []): SettingsDto {
  return settings([row("roles.reviewer.agent", agent, "you"), row("roles.reviewer.kind", "reviewer"), ...extra]);
}
