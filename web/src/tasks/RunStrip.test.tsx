// The run strip and the no-run block: every state's words and its one action.

// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { board, snapshot } from "./fixtures";
import { RunStrip, runStripModel, StartRunBlock } from "./RunStrip";
import { TasksScreen } from "./TasksScreen";

afterEach(cleanup);

const leaves = [
  { task: "SHP-4", status: "working", branch: "shprd/r1/SHP-4" },
  { task: "SHP-5", status: "reported" },
];

function api(action = vi.fn(async () => ({ ok: true, seq: 9 }))) {
  return { action } as never;
}

describe("run strip states", () => {
  it("running: sky dot, id, Running, Pause; End run… is a quiet button, no Close", () => {
    render(<RunStrip client={api()} board={board(snapshot([], { run_end: { can_close: false, leaves } }))} />);
    const strip = screen.getByTestId("run-strip");
    expect(strip.getAttribute("data-state")).toBe("running");
    expect(strip.querySelector(".run-dot")?.getAttribute("data-tone")).toBe("sky");
    expect(strip.textContent).toContain("r1");
    expect(strip.textContent).toContain("Running");
    expect(screen.getByRole("button", { name: "Pause" })).toBeDefined();
    expect(screen.getByRole("button", { name: "End run…" })).toBeDefined();
    expect(screen.queryByRole("button", { name: "Close run" })).toBeNull();
    expect(screen.queryByTestId("run-note")).toBeNull();
  });

  it("paused: amber dot, Paused, solid Resume and the note", () => {
    render(<RunStrip client={api()} board={board(snapshot([], { paused: true, run_end: { can_close: false, leaves } }))} />);
    expect(screen.getByTestId("run-strip").querySelector(".run-dot")?.getAttribute("data-tone")).toBe("amber");
    expect(screen.getByRole("button", { name: "Resume" }).className).toContain("solid");
    expect(screen.getByTestId("run-note").textContent).toContain("Agents already working keep going.");
  });

  it("Pause says Pausing… while it is sent", async () => {
    let done: () => void = () => undefined;
    const action = vi.fn(() => new Promise<{ ok: boolean; seq: number }>((resolve) => (done = () => resolve({ ok: true, seq: 1 }))));
    render(<RunStrip client={api(action as never)} board={board(snapshot([]))} />);
    fireEvent.click(screen.getByRole("button", { name: "Pause" }));
    expect(await screen.findByRole("button", { name: "Pausing…" })).toBeDefined();
    done();
    await waitFor(() => expect(screen.getByRole("button", { name: "Pause" })).toBeDefined());
  });

  it("all landed: green dot, Ready for you, Close run; no End run… without leaves", () => {
    render(<RunStrip client={api()} board={board(snapshot([], { run_end: { can_close: true, leaves: [] } }))} />);
    const strip = screen.getByTestId("run-strip");
    expect(strip.querySelector(".run-dot")?.getAttribute("data-tone")).toBe("green");
    expect(strip.textContent).toContain("Ready for you");
    expect(screen.getByRole("button", { name: "Close run" })).toBeDefined();
    expect(screen.queryByRole("button", { name: "End run…" })).toBeNull();
  });

  it("an integration PR set: Ready for you, End run… for what is left", () => {
    const state = snapshot([], {
      integration_pr: { base: "main", branch: "integration/r1", landed: 2, summary: { tasks: ["T1", "T2"], reviewed: 2, overrides: 0, checks_passed: true } },
      run_end: { can_close: false, leaves },
    });
    render(<RunStrip client={api()} board={board(state)} />);
    expect(screen.getByTestId("run-strip").textContent).toContain("Ready for you");
    expect(screen.queryByRole("button", { name: "Close run" })).toBeNull();
    expect(screen.getByRole("button", { name: "End run…" })).toBeDefined();
  });

  it("finished: dim dot, Finished, no Pause, End or Close, and Start new run", async () => {
    const action = vi.fn(async () => ({ ok: true, seq: 3 }));
    render(<RunStrip client={api(action)} board={board(snapshot([], { finished: true, run_end: { can_close: true, leaves } }))} />);
    const strip = screen.getByTestId("run-strip");
    expect(strip.querySelector(".run-dot")?.getAttribute("data-tone")).toBe("dim");
    expect(strip.textContent).toContain("Finished");
    for (const name of ["Pause", "Resume", "Close run", "End run…"]) {
      expect(screen.queryByRole("button", { name })).toBeNull();
    }
    fireEvent.click(screen.getByRole("button", { name: "Start new run" }));
    expect(screen.getByText("Start a new run?")).toBeDefined();
    fireEvent.click(within(screen.getByTestId("start-confirm")).getByRole("button", { name: "Start run" }));
    await waitFor(() => expect(action).toHaveBeenCalled());
  });

  it("an old service with no run_end: no End and no Close", () => {
    render(<RunStrip client={api()} board={board(snapshot([]))} />);
    expect(screen.queryByRole("button", { name: /End run/ })).toBeNull();
    expect(screen.queryByRole("button", { name: "Close run" })).toBeNull();
  });

  it("no run: the model is null and the strip draws nothing", () => {
    expect(runStripModel({ ...snapshot([]), run: null })).toBeNull();
    const { container } = render(<RunStrip client={api()} board={board({ ...snapshot([]), run: null })} />);
    expect(container.textContent).toBe("");
  });
});

describe("run confirms", () => {
  it("End run lists each leaf, sends exactly those ids, and Cancel sends nothing", async () => {
    const action = vi.fn(async () => ({ ok: true, seq: 3 }));
    render(<RunStrip client={api(action)} board={board(snapshot([], { run_end: { can_close: false, leaves } }))} />);
    fireEvent.click(screen.getByRole("button", { name: "End run…" }));
    const box = screen.getByTestId("end-run");
    expect(box.textContent).toContain("End run r1? 2 tasks aren't finished:");
    expect(box.textContent).toContain("SHP-4, working");
    expect(box.textContent).toContain("Their work stays on their branches. Nothing is deleted.");
    fireEvent.click(within(box).getByRole("button", { name: "Cancel" }));
    expect(action).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "End run…" }));
    fireEvent.click(within(screen.getByTestId("end-run")).getByRole("button", { name: "End run" }));
    await waitFor(() => expect(action).toHaveBeenCalledWith({ kind: "run.end", tasks: ["SHP-4", "SHP-5"] }));
  });

  it("a refusal says 'Close run: why', never an action id", async () => {
    const action = vi.fn(async () => {
      throw new Error("nope");
    });
    render(<RunStrip client={api(action as never)} board={board(snapshot([], { run_end: { can_close: true, leaves: [] } }))} />);
    fireEvent.click(screen.getByRole("button", { name: "Close run" }));
    fireEvent.click(within(screen.getByTestId("end-run")).getByRole("button", { name: "Close run" }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/^Close run: /);
    expect(alert.textContent).not.toContain("run.close");
  });
});

describe("no run", () => {
  it("is a left-aligned block with a natural-width Start run; no strip, no search, no chips, no Pause", () => {
    render(<TasksScreen client={api()} board={board({ ...snapshot([]), run: null })} onOpen={vi.fn()} onReview={vi.fn()} />);
    expect(screen.getByText("No run yet")).toBeDefined();
    expect(screen.getByText("A run is one batch of work. Start one and shprd begins on your tasks.")).toBeDefined();
    expect(screen.getByRole("button", { name: "Start run" }).className).toContain("primary-button");
    expect(screen.queryByTestId("run-strip")).toBeNull();
    expect(screen.queryByRole("searchbox")).toBeNull();
    expect(screen.queryByText("All statuses")).toBeNull();
    expect(screen.queryByRole("button", { name: "Pause" })).toBeNull();
  });

  it("Start run swaps in place to the confirm; a double press sends one run.start; a refusal says 'Start run:'", async () => {
    let fail = true;
    const action = vi.fn(async () => {
      if (fail) throw new Error("no release branch");
      return { ok: true, seq: 2 };
    });
    render(<StartRunBlock client={api(action as never)} board={board({ ...snapshot([]), run: null })} />);
    fireEvent.click(screen.getByRole("button", { name: "Start run" }));
    expect(screen.queryByText("No run yet")).toBeNull();
    expect(screen.getByText("Start a new run?")).toBeDefined();
    expect(screen.getByTestId("start-confirm").textContent).toMatch(/integration\/r\d+/);
    const go = within(screen.getByTestId("start-confirm")).getByRole("button", { name: "Start run" });
    fireEvent.click(go);
    fireEvent.click(go);
    const alert = await screen.findByRole("alert");
    expect(action).toHaveBeenCalledTimes(1);
    expect(alert.textContent).toMatch(/^Start run: /);
    expect(alert.textContent).not.toContain("run.start");
    fail = false;
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.getByText("No run yet")).toBeDefined();
  });
});
