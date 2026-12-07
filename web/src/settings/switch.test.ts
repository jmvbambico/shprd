// SHP-301: a model picked under another program's tab switches the program too,
// with an access mode that program offers, in one save, for every role and line.

import { describe, expect, it } from "vitest";

import type { ProgramDto, RosterDto } from "../gen";
import { chooseModel, fitSelection, foldSwitch, lineWrites, menusOf, pickRefusal, switchWrites, withLine, workerLines } from "./menu";
import { ROSTER, row, settings } from "./testkit";

const base = ROSTER.programs[0]!;
function program(id: string, extra: Partial<ProgramDto> = {}): ProgramDto {
  return {
    ...base,
    id,
    name: id,
    installed: true,
    models: [{ id: `${id}-m`, name: `${id} model`, efforts: [], fast: false }],
    efforts: ["low", "high"],
    fast: false,
    permissions: [{ id: "ask", label: "Ask" }],
    default_permission: "ask",
    ...extra,
  };
}
const roster: RosterDto = {
  ...ROSTER,
  programs: [
    program("claude", { vendor: "anthropic", permissions: [{ id: "manual", label: "Ask" }, { id: "plan", label: "Plan" }], readonly_permission: "plan" }),
    program("codex", {
      vendor: "openai",
      models: [{ id: "gpt-6-luna", name: "GPT-6 Luna", efforts: ["low", "high"], fast: false }],
      permissions: [{ id: "read-only", label: "Read only" }, { id: "auto", label: "Auto" }],
      readonly_permission: "read-only",
      permission_across: { "claude:plan": "read-only" },
    }),
    program("pi", { vendor: "pi", needs_provider: true, multi_model: true, permissions: [{ id: "default", label: "Default" }, { id: "read-only", label: "Read only" }], readonly_permission: "read-only" }),
  ],
};
const menus = menusOf(roster);
const reviewer = (agent: string, extra: ReturnType<typeof row>[] = []) =>
  settings([row("roles.reviewer.agent", agent, "you"), row("roles.reviewer.kind", "reviewer"), ...extra]);

describe("switching the program with the model", () => {
  it("pi → codex on a reviewer writes the program, the model and read-only, program first", () => {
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
    const doc = settings([row("roles.worker.agent", "codex", "you"), row("roles.worker.perm", "auto", "you")]);
    const before = { agent: "codex", model: "gpt-6-luna", effort: "high", fast: true, perm: "auto" };
    const next = fitSelection(doc, roster, "worker", before, chooseModel(menus, before, "pi", "pi-m"));
    expect(next).toMatchObject({ agent: "pi", model: "pi-m", fast: false });
    expect(["default", "read-only", null]).toContain(next.perm);
  });

  it("claude's plan becomes codex's read-only through the across table", () => {
    const before = { agent: "claude", model: null, effort: null, fast: false, perm: "plan" };
    const next = fitSelection(settings(), roster, "worker", before, chooseModel(menus, before, "codex", "gpt-6-luna"));
    expect(next.perm).toBe("read-only");
  });

  it("an Everywhere switch takes out the program this repository holds, folded as one repository write", () => {
    const doc = reviewer("pi");
    doc.values.find((v) => v.key === "roles.reviewer.agent")!.source = "repo_entry";
    const before = { agent: "pi", model: null, effort: null, fast: false, perm: null };
    const next = fitSelection(doc, roster, "reviewer", before, chooseModel(menus, before, "codex", "gpt-6-luna"));
    const folded = foldSwitch(switchWrites(doc, roster, "reviewer", before, next, false));
    expect(folded[0]).toMatchObject({ key: "roles.reviewer.agent", value: null, repo: true });
    expect(folded.find((w) => w.value === "codex")?.repo).toBeUndefined();
  });

  it("a refusal says what was picked, never pi/<provider>", () => {
    const text = pickRefusal(
      "`roles.reviewer.model` would be refused: role `reviewer` names the model `pi/gpt-6-luna`: `pi` needs a provider: write `pi/<provider>/gpt-6-luna`",
      "Codex · GPT-6 Luna",
      "reviewer",
    );
    expect(text).toBe("Codex · GPT-6 Luna can't be used as reviewer: pi needs a provider; pick one of its listed models.");
  });
});
