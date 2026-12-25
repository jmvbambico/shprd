// The Graph view draws what the desktop's `graphRows` returns for the same board,
// and a click opens the task.

// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ApiClient } from "../api/client";
import { board, snapshot, task } from "../tasks/fixtures";
import { graphRows } from "../../../host/herdr-desktop/mods/lib/tree.js";
import { GraphScreen } from "./GraphScreen";

afterEach(cleanup);

const api = new ApiClient({ fetch: (() => Promise.reject(new Error("offline"))) as never });

const tasks = () => [
  task("SHP-1", "done", { title: "shprd test one", phase: "Phase A" }),
  task("SHP-2", "working", { title: "shprd test two", phase: "Phase A", deps: ["SHP-1"] }),
  task("SHP-3", "queued", { title: "shprd test three", phase: "Phase A", deps: ["SHP-2"] }),
];

describe("Graph view: web = desktop", () => {
  it("draws every row graphRows gives: phase, tree lines, status word", () => {
    const state = snapshot(tasks());
    render(<GraphScreen client={api} board={board(state)} onOpen={vi.fn()} />);
    const rows = graphRows(state, null, []);
    const phase = rows.find((row) => row.kind === "phase");
    expect(phase?.kind === "phase" && screen.getByText(phase.name)).toBeTruthy();
    const nodes = screen.getAllByRole("listitem");
    const want = rows.filter((row) => row.kind === "task");
    expect(nodes).toHaveLength(want.length);
    want.forEach((row, at) => {
      if (row.kind !== "task") return;
      expect(nodes[at]?.textContent).toContain(row.guide);
      expect(nodes[at]?.textContent).toContain(row.id);
      expect(nodes[at]?.textContent).toContain(row.word);
    });
    expect(nodes[2]?.textContent).toContain("└─");
    expect(nodes[2]?.textContent).toContain("waits SHP-2");
  });

  it("opens a task on click", () => {
    const onOpen = vi.fn();
    render(<GraphScreen client={api} board={board(snapshot(tasks()))} onOpen={onOpen} />);
    fireEvent.click(screen.getByText("shprd test two"));
    expect(onOpen).toHaveBeenCalledWith("SHP-2");
  });

  it("says so when there are no tasks", () => {
    render(<GraphScreen client={api} board={board(snapshot([]))} onOpen={vi.fn()} />);
    expect(screen.getByText("No tasks yet.")).toBeTruthy();
  });
});
