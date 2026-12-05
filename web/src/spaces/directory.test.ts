import { describe, expect, it } from "vitest";

import type { LiveAgentsDto, LiveRepoDto, LiveViewDto, RepoDto } from "../gen";
import { age, agentRows, initialOf, repoFromAddress, spaceRows } from "./directory";

const repos: RepoDto[] = [
  { id: "a1", root: "/r/a", dir: "/r/a", name: "shprd", branch: "integration/m13.7" },
  { id: "b2", root: "/r/b", dir: "/r/b", name: "jmanager", branch: "main" },
];

function live(entries: LiveRepoDto[]): LiveAgentsDto {
  return { repos: entries, version: "v1" };
}

function view(
  repo: string,
  needs: number,
  working: number,
  rest: Partial<Pick<LiveViewDto, "live_agents" | "tasks" | "role_titles">>,
): LiveViewDto {
  return {
    live_agents: [],
    tasks: [],
    role_titles: {},
    ...rest,
    spaces: [{ repo, id: `sp-${repo}`, name: repo, folder: `/r/${repo}`, branch: "x", working, needs_you: needs, stale: false }],
  };
}

const worker = {
  id: "ag1",
  space: "sp-a1",
  task: "SHP-1",
  role: "worker",
  program: "claude",
  state: "working",
  terminal: "t1",
  since_ms: 1_000,
};
const coordinator = { ...worker, id: "ag2", task: null, role: "coordinator", state: "idle" };
const finished = { ...worker, id: "ag3", state: "done" };

describe("spaceRows", () => {
  it("lists every repository with its name, branch, colour and counts", () => {
    const rows = spaceRows(
      repos,
      live([
        { repo: "a1", stale: false, view: view("a1", 2, 1, { live_agents: [worker], tasks: [], role_titles: {} }) },
        { repo: "b2", stale: false, view: view("b2", 0, 0, { live_agents: [], tasks: [], role_titles: {} }) },
      ]),
    );
    expect(rows.map((row) => [row.name, row.branch, row.needs, row.working, row.checked])).toEqual([
      ["shprd", "integration/m13.7", 2, 1, true],
      ["jmanager", "main", 0, 0, true],
    ]);
    expect(rows[0]!.colour).not.toBe(rows[1]!.colour);
    expect(rows[0]!.initial).toBe("S");
  });

  it("reads a space nothing answered for as not checked, never as zero", () => {
    const rows = spaceRows(repos, live([{ repo: "a1", stale: false, view: null }]));
    expect(rows.map((row) => [row.needs, row.checked])).toEqual([
      [null, false],
      [null, false],
    ]);
    expect(spaceRows(repos, null).every((row) => !row.checked && row.needs === null)).toBe(true);
  });

  it("calls a last-known board stale, not checked, but still counts it", () => {
    const rows = spaceRows(repos, live([{ repo: "a1", stale: true, view: view("a1", 3, 0, { live_agents: [], tasks: [], role_titles: {} }) }]));
    expect(rows[0]!.checked).toBe(false);
    expect(rows[0]!.needs).toBe(3);
  });
});

describe("agentRows", () => {
  const ok = live([
    {
      repo: "a1",
      stale: false,
      view: view("a1", 0, 1, {
        live_agents: [coordinator, worker, finished],
        tasks: [{ id: "SHP-1", title: "Tunnel card", status: "working", derived: { status: "working", for_you: true } }],
        role_titles: { coordinator: "Assistant" },
      }),
    },
    { repo: "b2", stale: false, view: null },
  ]);

  it("names each agent by task or space, drops finished ones, and puts working first", () => {
    const { rows, unchecked } = agentRows(repos, ok);
    expect(rows.map((row) => [row.title, row.role, row.state])).toEqual([
      ["Tunnel card", "Worker · claude", "working"],
      ["shprd", "Assistant · claude", "idle"],
    ]);
    expect(unchecked).toEqual(["jmanager"]);
  });

  it("says every space is unchecked before the first read", () => {
    expect(agentRows(repos, null)).toEqual({ rows: [], unchecked: ["shprd", "jmanager"] });
  });
});

describe("helpers", () => {
  it("ages an agent in the shortest unit", () => {
    expect(age(undefined)).toBe("");
    expect(age(1_000_000, 1_020_000)).toBe("now");
    expect(age(0, 4 * 60_000)).toBe("4m");
    expect(age(0, 3 * 3_600_000)).toBe("3h");
    expect(age(0, 2 * 86_400_000)).toBe("2d");
  });

  it("takes a letter, and a space from the address by id or folder", () => {
    expect(initialOf("  jmanager")).toBe("J");
    expect(initialOf("")).toBe("?");
    expect(repoFromAddress(repos, "?repo=b2")).toBe("b2");
    expect(repoFromAddress(repos, "?repo=/r/a")).toBe("a1");
    expect(repoFromAddress(repos, "")).toBeNull();
  });
});
