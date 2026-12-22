// The wide window: the sidebar's Spaces and Agents, the rail on a tablet, and the
// space switch that re-scopes the page.

// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { json, reads, scripted } from "../settings/testkit";
import { Shell } from "./Shell";

afterEach(() => {
  cleanup();
  globalThis.history.replaceState(null, "", "/");
});

function width(px: number) {
  Object.defineProperty(globalThis, "innerWidth", { value: px, configurable: true, writable: true });
}

const task = (id: string, title: string, status: string, derived: string) => ({
  id,
  title,
  status,
  derived: { status: derived, for_you: true },
  scope: [],
  acceptance: [],
  tags: [],
  skills: [],
  deps: [],
  attempts: [],
  added_at_ms: 0,
  touched_at_ms: 0,
  accepted_failure: false,
});

const board = (repo: string, tasks: unknown[]) => ({
  seq: 3,
  version: `v-${repo}`,
  run: { id: "r1", repo, base_branch: "main", integration_branch: "integration/m13.7" },
  tasks,
  agents: [],
  needs: [],
  asks: [],
  finished: false,
  paused: false,
  spaces: [{ id: "sp-x", name: "x", folder: repo, branch: "integration/m13.7" }],
  live_agents: [],
  role_titles: {},
});

const repos = {
  repos: [
    { id: "a1", root: "/r/a", dir: "/r/a", name: "shprd", branch: "integration/m13.7" },
    { id: "b2", root: "/r/b", dir: "/r/b", name: "jmanager", branch: "main" },
  ],
};

const space = (repo: string, needs: number, working: number) => ({
  repo,
  id: `sp-${repo}`,
  name: repo,
  folder: `/r/${repo}`,
  branch: "x",
  working,
  needs_you: needs,
  stale: false,
});

const liveAgents = {
  version: "L1",
  repos: [
    {
      repo: "a1",
      stale: false,
      view: {
        spaces: [space("a1", 1, 1)],
        live_agents: [
          { id: "g1", space: "sp-a1", task: "T1", role: "worker", program: "claude", state: "working", terminal: "t", since_ms: Date.now() - 180_000 },
        ],
        tasks: [{ id: "T1", title: "Add the board", status: "working", derived: { status: "working" } }],
        role_titles: {},
      },
    },
    { repo: "b2", stale: true, view: null },
  ],
};

const chat = json(200, { space: "coordinator", program: null, session: null, messages: [], cursor: "", more: false, note: null });

beforeEach(() => width(1280));

function routes(extra: Record<string, ReturnType<typeof json>> = {}) {
  return reads({
    "GET /api/repos": json(200, repos),
    "GET /api/live-agents": json(200, liveAgents),
    "GET /api/state": json(200, board("/r/a", [task("T1", "Add the board", "working", "working"), task("T2", "Reviewed thing", "passed", "ready")])),
    "GET /api/asks": json(200, { asks: [] }),
    "GET /api/chat": chat,
    "GET /api/tunnels": json(200, { on: true, starting: false, at: 0, password_set: true, default_provider: "x", providers: [] }),
    "GET /api/tasks/T2/changes": json(200, { task: "T2", base: "b", branch: "f", merge_base: "m", commit_count: 0, commits: [], files: [], added: 0, deleted: 0 }),
    "GET /api/settings": json(200, { values: [], problems: [] }),
    ...extra,
  });
}

const mount = (api: ReturnType<typeof scripted>["api"]) =>
  render(<Shell client={api} reauth={false} onReauthClose={vi.fn()} onSignedOut={vi.fn()} />);

/** The test environment has no localStorage: a small one, so "Grouped" can be remembered. */
const memory = new Map<string, string>();
vi.stubGlobal("localStorage", {
  getItem: (key: string) => memory.get(key) ?? null,
  setItem: (key: string, value: string) => void memory.set(key, value),
  removeItem: (key: string) => void memory.delete(key),
});

describe("the wide window", () => {
  it("lists every space with its branch, the open one with its tasks, and every agent", async () => {
    const { api } = scripted(routes());
    mount(api);
    const nav = await screen.findByRole("navigation", { name: "Spaces and agents" });
    expect(await within(nav).findByRole("button", { name: /^shprd/ })).toBeDefined();
    expect(within(nav).getByRole("button", { name: /^jmanager/ })).toBeDefined();
    expect(within(nav).getByText("⎇ integration/m13.7")).toBeDefined();
    // The open space shows its task tree; a stale one says it was not checked.
    expect(await within(nav).findByRole("list", { name: "shprd tasks" })).toBeDefined();
    expect(within(nav).getByText("not checked")).toBeDefined();
    // The agent: task, role · program, space · state · age.
    expect(within(nav).getByText("Worker · claude")).toBeDefined();
    expect(within(nav).getByText(/shprd · working · 3m/)).toBeDefined();
    expect(within(nav).getByText(/Not checked: jmanager/)).toBeDefined();
    // The status row closes the page.
    expect(await screen.findByText("service up")).toBeDefined();
    expect(await screen.findByRole("button", { name: "Tunnel on" })).toBeDefined();
    expect(screen.getByRole("tab", { name: "Assistant" })).toBeDefined();
    expect(within(screen.getByRole("group", { name: "Panel" })).getByRole("button", { name: "Graph" })).toBeDefined();
  });

  it("the Agents header has a Grouped switch: off by default, on puts agents under their space, remembered", async () => {
    globalThis.localStorage.removeItem("agents.grouped");
    const { api } = scripted(routes());
    mount(api);
    const nav = await screen.findByRole("navigation", { name: "Spaces and agents" });
    const toggle = await within(nav).findByRole("switch", { name: "Grouped" });
    expect(toggle.getAttribute("aria-checked")).toBe("false");
    expect(await within(nav).findByText(/shprd · working · 3m/)).toBeDefined();
    expect(within(nav).queryByRole("region", { name: "shprd" })).toBeNull();
    fireEvent.click(toggle);
    expect(globalThis.localStorage.getItem("agents.grouped")).toBe("true");
    expect(within(nav).getByRole("region", { name: "shprd" })).toBeDefined();
    expect(within(nav).getByText(/^working · 3m/)).toBeDefined();
    globalThis.localStorage.removeItem("agents.grouped");
  });

  it("opens the first listed space and reads its board with ?repo= from the first request", async () => {
    const { api, calls } = scripted(routes());
    mount(api);
    await screen.findByRole("tab", { name: "Assistant" });
    expect(globalThis.location.search).toBe("?repo=a1");
    // The tab can paint before the first board read leaves: wait for the request.
    await vi.waitFor(() => expect(calls.some((call) => call.url.startsWith("/api/state"))).toBe(true), { timeout: 10_000 });
    const states = calls.filter((call) => call.url.startsWith("/api/state"));
    expect(states.every((call) => call.url.includes("repo=a1"))).toBe(true);
  });

  it("says where spaces come from when there are none", async () => {
    const { api } = scripted(routes({ "GET /api/repos": json(200, { repos: [] }), "GET /api/live-agents": json(200, { repos: [], version: "L" }) }));
    mount(api);
    expect(await screen.findByText("Spaces are added from the desktop app.")).toBeDefined();
  });

  it("switching space writes ?repo=, re-scopes the reads and drops the open thread", async () => {
    const { api, calls } = scripted(routes());
    mount(api);
    fireEvent.click((await screen.findAllByText("Add the board"))[0]!);
    expect(await screen.findByRole("tab", { name: "T1" })).toBeDefined();
    fireEvent.click(await screen.findByRole("button", { name: /^jmanager/ }));
    expect(globalThis.location.search).toBe("?repo=b2");
    // A fresh space: its tab strip holds only the coordinator.
    expect(screen.queryByRole("tab", { name: "T1" })).toBeNull();
    await vi.waitFor(() => expect(calls.some((call) => call.url.startsWith("/api/state") && call.url.includes("repo=b2"))).toBe(true));
  });

  it("an agent row of another space opens its task there, and the Accept card names the space", async () => {
    const { api } = scripted(
      routes({
        "GET /api/live-agents": json(200, {
          ...liveAgents,
          repos: [
            { ...liveAgents.repos[0]!, view: { ...liveAgents.repos[0]!.view!, live_agents: [], tasks: [] } },
            {
              repo: "b2",
              stale: false,
              view: {
                spaces: [space("b2", 0, 1)],
                live_agents: [{ id: "g9", space: "sp-b2", task: "T2", role: "worker", program: "codex", state: "working", terminal: "t", since_ms: Date.now() }],
                tasks: [{ id: "T2", title: "Reviewed thing", status: "working", derived: { status: "working" } }],
                role_titles: {},
              },
            },
          ],
        }),
      }),
    );
    mount(api);
    const nav = await screen.findByRole("navigation", { name: "Spaces and agents" });
    fireEvent.click(await within(nav).findByText("Worker · codex"));
    expect(globalThis.location.search).toBe("?repo=b2");
    expect(await screen.findByRole("tab", { name: "T2" })).toBeDefined();
    fireEvent.click(await screen.findByRole("button", { name: "Accept" }));
    const dialog = await screen.findByRole("dialog", { name: /T2/ });
    expect(within(dialog).getByTestId("accept-space").textContent).toBe("in jmanager");
  });
});

describe("the tablet", () => {
  it("folds the sidebar to a rail of initials and opens Tasks as a drawer", async () => {
    width(900);
    const { api } = scripted(routes());
    mount(api);
    const rail = await screen.findByRole("navigation", { name: "Spaces" });
    expect(await within(rail).findByRole("button", { name: "shprd" })).toBeDefined();
    expect(within(rail).getByRole("button", { name: "jmanager, not checked" })).toBeDefined();
    expect(screen.queryByRole("navigation", { name: "Spaces and agents" })).toBeNull();
    const panel = document.querySelector(".wpanel")!;
    expect(panel.getAttribute("data-open")).toBe("false");
    fireEvent.click(screen.getByRole("button", { name: "Tasks ▸" }));
    expect(panel.getAttribute("data-open")).toBe("true");
    fireEvent.click(screen.getByRole("button", { name: "Close tasks" }));
    expect(panel.getAttribute("data-open")).toBe("false");
  });
});
