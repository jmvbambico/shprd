// The phone: the space picker in the title, four bottom tabs, the needs-you strip
// and Review as a full-screen page.

// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { json, reads, scripted } from "../settings/testkit";
import { Shell } from "./Shell";

afterEach(() => {
  cleanup();
  globalThis.history.replaceState(null, "", "/");
});
beforeEach(() => {
  Object.defineProperty(globalThis, "innerWidth", { value: 390, configurable: true, writable: true });
});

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

const board = {
  seq: 3,
  version: "v1",
  run: { id: "r1", repo: "/r/a", base_branch: "main", integration_branch: "integration/m13.7" },
  tasks: [task("SHP-1", "Working thing", "working", "working"), task("SHP-2", "Reviewed thing", "passed", "needs_you")],
  agents: [],
  needs: [],
  asks: [],
  finished: false,
  paused: false,
  spaces: [{ id: "sp-x", name: "x", folder: "/r/a", branch: "integration/m13.7" }],
  live_agents: [],
  role_titles: {},
};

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

const agent = (id: string, task: string | null, role: string, program: string, state: string) => ({
  id,
  space: "s",
  task,
  role,
  program,
  state,
  terminal: "t",
  since_ms: Date.now() - 180_000,
});

const live = {
  version: "L1",
  repos: [
    {
      repo: "a1",
      stale: false,
      view: {
        spaces: [space("a1", 1, 1)],
        live_agents: [agent("g1", "SHP-1", "worker", "claude", "working"), agent("g0", null, "coordinator", "claude", "idle")],
        tasks: [{ id: "SHP-1", title: "Working thing", status: "working", derived: { status: "working" } }],
        role_titles: {},
      },
    },
    {
      repo: "b2",
      stale: false,
      view: {
        spaces: [space("b2", 2, 1)],
        live_agents: [agent("g2", "JM-9", "worker", "codex", "working")],
        tasks: [{ id: "JM-9", title: "Other repo task", status: "working", derived: { status: "working" } }],
        role_titles: {},
      },
    },
  ],
};

const chat = json(200, { space: "coordinator", program: null, session: null, messages: [], cursor: "", more: false, note: null });

function mount() {
  const { api, calls } = scripted(
    reads({
      "GET /api/repos": json(200, repos),
      "GET /api/live-agents": json(200, live),
      "GET /api/state": json(200, board),
      "GET /api/asks": json(200, { asks: [] }),
      "GET /api/chat": chat,
      "GET /api/tunnels": json(200, {}),
      "GET /api/tasks/SHP-2/changes": json(200, { task: "SHP-2", base: "b", branch: "f", merge_base: "m", commit_count: 0, commits: [], files: [], added: 0, deleted: 0 }),
      "GET /api/settings": json(200, { values: [], problems: [] }),
    }),
  );
  render(<Shell client={api} reauth={false} onReauthClose={vi.fn()} onSignedOut={vi.fn()} />);
  return calls;
}

/** The test environment has no localStorage: a small one, so "Grouped" can be remembered. */
const memory = new Map<string, string>();
vi.stubGlobal("localStorage", {
  getItem: (key: string) => memory.get(key) ?? null,
  setItem: (key: string, value: string) => void memory.set(key, value),
  removeItem: (key: string) => void memory.delete(key),
});

describe("the phone: space picker", () => {
  it("makes the title the picker, lists every space and writes ?repo=", async () => {
    const calls = mount();
    const title = await screen.findByRole("button", { name: /Change space/ });
    expect(title.textContent).toContain("shprd ▾");
    expect(title.textContent).toContain("integration/m13.7");
    fireEvent.click(title);
    const sheet = screen.getByRole("dialog", { name: "Spaces" });
    expect(within(sheet).getByRole("button", { name: /jmanager/ }).textContent).toContain("1 working");
    expect(within(sheet).getByRole("button", { name: /jmanager/ }).textContent).toContain("2");
    expect(within(sheet).getByText("Spaces are added from the desktop app.")).toBeDefined();
    fireEvent.click(within(sheet).getByRole("button", { name: /jmanager/ }));
    expect(screen.queryByRole("dialog", { name: "Spaces" })).toBeNull();
    expect(globalThis.location.search).toBe("?repo=b2");
    await screen.findByRole("button", { name: /Space: jmanager/ });
    expect(calls.some((call) => call.url.startsWith("/api/state") && call.url.includes("repo=b2"))).toBe(true);
  });
});

describe("the phone: tabs", () => {
  it("has four tabs; Tasks badges the needs-you total, Agents the working count", async () => {
    mount();
    const nav = await screen.findByRole("navigation", { name: "Screens" });
    expect(within(nav).getAllByRole("button").map((button) => button.textContent?.replace(/\d+/, ""))).toEqual([
      "☑Tasks",
      "◉Agents",
      "💬Chat",
      "⋯More",
    ]);
    // 1 here (the ready task) + 2 in jmanager.
    expect(await within(nav).findByLabelText("3 need you")).toBeDefined();
    expect(within(nav).getByLabelText("2 working")).toBeDefined();
  });

  it("Agents is one list by default (each row names its space), and Grouped is remembered", async () => {
    globalThis.localStorage.removeItem("agents.grouped");
    mount();
    fireEvent.click(await screen.findByRole("button", { name: /Agents/ }));
    const toggle = await screen.findByRole("switch", { name: "Grouped" });
    expect(toggle.getAttribute("aria-checked")).toBe("false");
    expect(screen.queryByRole("region", { name: "jmanager" })).toBeNull();
    expect(screen.getByText(/jmanager · working/)).toBeDefined();
    fireEvent.click(toggle);
    expect(globalThis.localStorage.getItem("agents.grouped")).toBe("true");
    expect(screen.getByRole("region", { name: "jmanager" })).toBeDefined();
    globalThis.localStorage.removeItem("agents.grouped");
  });

  it("Agents groups every live agent by space when Grouped is on, and a tap in another space switches and opens its task", async () => {
    globalThis.localStorage.setItem("agents.grouped", "true");
    mount();
    fireEvent.click(await screen.findByRole("button", { name: /Agents/ }));
    const other = await screen.findByRole("region", { name: "jmanager" });
    expect(screen.getByRole("region", { name: "shprd" })).toBeDefined();
    expect(within(other).getByText(/working · 3m/)).toBeDefined();
    fireEvent.click(within(other).getByRole("button", { name: /Other repo task/ }));
    await screen.findByRole("button", { name: /Space: jmanager/ });
    expect(globalThis.location.search).toBe("?repo=b2");
    globalThis.localStorage.removeItem("agents.grouped");
  });

  it("Chat is the coordinator's with Terminal as its switch; More has Settings and Sign out", async () => {
    mount();
    fireEvent.click(await screen.findByRole("button", { name: /Chat/ }));
    expect(await screen.findByRole("group", { name: "View" })).toBeDefined();
    expect(screen.getByRole("button", { name: "Terminal" })).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: /More/ }));
    expect(screen.getByRole("button", { name: "Settings" })).toBeDefined();
    expect(screen.getByRole("button", { name: "Sign out" })).toBeDefined();
  });
});

describe("the phone: needs-you strip and Review", () => {
  it("counts a task ready for the person's Accept as needs-you", async () => {
    const ready = { ...board, tasks: [task("SHP-2", "Reviewed thing", "passed", "ready")] };
    const { api } = scripted(
      reads({
        "GET /api/repos": json(200, repos),
        "GET /api/live-agents": json(200, live),
        "GET /api/state": json(200, ready),
        "GET /api/asks": json(200, { asks: [] }),
        "GET /api/chat": chat,
        "GET /api/tunnels": json(200, {}),
      }),
    );
    render(<Shell client={api} reauth={false} onReauthClose={vi.fn()} onSignedOut={vi.fn()} />);
    const strip = await screen.findByTestId("needs-strip");
    await within(strip).findByRole("button", { name: "Review" });
    expect(strip.textContent).toContain("1 needs you");
    expect(strip.textContent).toContain("Review SHP-2");
  });

  it("pins the strip, opens the picker from 'other spaces' and Review as a full-screen page naming the space", async () => {
    mount();
    const strip = await screen.findByTestId("needs-strip");
    await within(strip).findByRole("button", { name: "Review" });
    expect(strip.textContent).toContain("1 needs you");
    expect(strip.textContent).toContain("Review SHP-2");
    fireEvent.click(within(strip).getByRole("button", { name: /and 2 in other spaces/ }));
    expect(screen.getByRole("dialog", { name: "Spaces" })).toBeDefined();
  });

  it("Review opens the Accept card as a full-screen sheet with the space named", async () => {
    mount();
    const strip = await screen.findByTestId("needs-strip");
    fireEvent.click(await within(strip).findByRole("button", { name: "Review" }));
    const dialog = await screen.findByRole("dialog", { name: /SHP-2/ });
    expect(dialog.className).toContain("sheet");
    expect((await screen.findByTestId("accept-space")).textContent).toContain("shprd");
    expect(screen.getByRole("button", { name: "Accept" })).toBeDefined();
  });
});
