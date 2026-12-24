// The Tasks screen's states — loading, empty, error, data — and the paths from a
// tap to the service: add a task, start one, search, filter, fold, open.

// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { json, scripted } from "../settings/testkit";
import { board, proposeDrop, snapshot, task } from "./fixtures";
import { TasksScreen } from "./TasksScreen";

beforeEach(() => {
  try {
    globalThis.localStorage?.clear();
  } catch {
    // jsdom may not give storage; the screen works the same.
  }
});
afterEach(cleanup);

const none = () => scripted({}).api;

describe("TasksScreen pause", () => {
  it("Pause sends run.pause and a paused board says Paused and offers Resume", async () => {
    const action = vi.fn(async () => ({ ok: true, seq: 5 }));
    const api = { ...none(), action } as never;
    const reload = vi.fn(async () => undefined);
    const { rerender } = render(
      <TasksScreen client={api} board={board(snapshot([]), { reload })} onOpen={vi.fn()} onReview={vi.fn()} />,
    );
    expect(screen.queryByText("Paused")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /Pause/ }));
    await waitFor(() => expect(action).toHaveBeenCalledWith({ kind: "run.pause" }));
    await waitFor(() => expect(reload).toHaveBeenCalled());

    rerender(
      <TasksScreen client={api} board={board(snapshot([], { paused: true }), { reload })} onOpen={vi.fn()} onReview={vi.fn()} />,
    );
    expect(screen.getByText("Paused")).toBeDefined();
    expect(screen.queryByTestId("run-note")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /Resume/ }));
    await waitFor(() => expect(action).toHaveBeenCalledWith({ kind: "run.resume" }));
  });
});

describe("TasksScreen end of run", () => {
  const settled = { can_close: true, close_note: "every task landed straight into main", leaves: [] };
  const unfinished = {
    can_close: false,
    leaves: [{ task: "T1", status: "working", branch: "shprd/r1/T1" }],
  };

  it("offers Close run once every task has landed, says why it is safe, and sends run.close on confirm", async () => {
    const action = vi.fn(async () => ({ ok: true, seq: 6 }));
    const api = { ...none(), action } as never;
    const reload = vi.fn(async () => undefined);
    render(
      <TasksScreen client={api} board={board(snapshot([], { run_end: settled }), { reload })} onOpen={vi.fn()} onReview={vi.fn()} />,
    );
    expect(screen.queryByRole("button", { name: /End run/ })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Close run" }));
    expect(screen.getByTestId("end-run").textContent).toContain("every task landed straight into main");
    expect(action).not.toHaveBeenCalled();
    fireEvent.click(within(screen.getByTestId("end-run")).getByRole("button", { name: "Close run" }));
    await waitFor(() => expect(action).toHaveBeenCalledWith({ kind: "run.close" }));
    await waitFor(() => expect(reload).toHaveBeenCalled());
  });

  it("offers End run naming the tasks it leaves, and sends run.end with them only on confirm", async () => {
    const action = vi.fn(async () => ({ ok: true, seq: 6 }));
    const api = { ...none(), action } as never;
    render(
      <TasksScreen client={api} board={board(snapshot([], { run_end: unfinished }))} onOpen={vi.fn()} onReview={vi.fn()} />,
    );
    expect(screen.queryByRole("button", { name: "Close run" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "More run actions" }));
    fireEvent.click(screen.getByRole("menuitem", { name: /End run/ }));
    expect(screen.getByTestId("end-run").textContent).toContain("T1, working");
    expect(action).not.toHaveBeenCalled();
    fireEvent.click(within(screen.getByTestId("end-run")).getByRole("button", { name: "End run" }));
    await waitFor(() => expect(action).toHaveBeenCalledWith({ kind: "run.end", tasks: ["T1"] }));
  });

  it("offers nothing once the run is over or the service does not say", () => {
    render(<TasksScreen client={none()} board={board(snapshot([]))} onOpen={vi.fn()} onReview={vi.fn()} />);
    expect(screen.queryByRole("button", { name: "Close run" })).toBeNull();
    expect(screen.queryByRole("button", { name: /End run/ })).toBeNull();
  });
});

describe("TasksScreen states", () => {
  it("says it is reading while there is no answer yet", () => {
    render(<TasksScreen client={none()} board={board(null)} onOpen={vi.fn()} onReview={vi.fn()} />);
    expect(screen.getByText("Reading the board…")).toBeDefined();
  });

  it("says why, and offers another try, when the service never answered", () => {
    const reload = vi.fn(async () => undefined);
    render(
      <TasksScreen
        client={none()}
        board={board(null, { phase: "error", error: "Can't reach shprd. Is the service running?", reload })}
        onOpen={vi.fn()}
        onReview={vi.fn()}
      />,
    );
    expect(screen.getByRole("alert").textContent).toContain("Can't reach shprd");
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(reload).toHaveBeenCalled();
  });

  it("an empty run says how to add the first task", () => {
    render(<TasksScreen client={none()} board={board(snapshot([]))} onOpen={vi.fn()} onReview={vi.fn()} />);
    expect(screen.getByText("No tasks yet.")).toBeDefined();
  });

  it("with no run open it offers no Start run: the first message or task opens one", () => {
    const state = { ...snapshot([]), run: null } as never;
    render(<TasksScreen client={none()} board={board(state)} onOpen={vi.fn()} onReview={vi.fn()} />);
    expect(screen.queryByRole("button", { name: "Start run" })).toBeNull();
    expect(screen.getByText("No tasks yet. Tell the coordinator what you want built.")).toBeDefined();
  });

  it("a search that hides every row says no match, not 'No tasks yet'", () => {
    const need = { seq: 1, body: "the self-update failed", default_action: "", kind: "decision", actions: [], key: "k", for_you: true };
    const state = { ...snapshot([]), needs: [need] } as never;
    render(<TasksScreen client={none()} board={board(state)} onOpen={vi.fn()} onReview={vi.fn()} />);
    expect(screen.getAllByText("the self-update failed").length).toBeGreaterThan(0);
    fireEvent.change(screen.getByRole("searchbox"), { target: { value: "zzz" } });
    expect(screen.queryByText("No tasks yet.")).toBeNull();
    expect(screen.getByText(/No tasks match/)).toBeDefined();
  });
});

describe("TasksScreen with data", () => {
  const state = snapshot([
    task("T1", "needs_you", { derived: { status: "needs_you", need: "asks", for_you: true } }),
    task("T2", "ready"),
    task("T3", "working"),
    task("T4", "to_do"),
    task("T5", "done"),
  ]);

  it("groups by derived status with For you first and Done as one line", () => {
    render(<TasksScreen client={none()} board={board(state)} onOpen={vi.fn()} onReview={vi.fn()} />);
    const you = screen.getByRole("button", { name: /For you/ });
    expect(you.textContent).toContain("2");
    expect(screen.getByRole("button", { name: /1 done/ })).toBeDefined();
    expect(screen.queryByText("Title of T5")).toBeNull();
    // the count badges
    expect(screen.getByLabelText("1 need you")).toBeDefined();
    expect(screen.getByLabelText("1 ready")).toBeDefined();
  });

  it("opens a task's thread from its row, and its review card from the Review pill", () => {
    const onOpen = vi.fn();
    const onReview = vi.fn();
    render(<TasksScreen client={none()} board={board(state)} onOpen={onOpen} onReview={onReview} />);
    fireEvent.click(screen.getByText("Title of T3"));
    expect(onOpen).toHaveBeenCalledWith("T3");
    fireEvent.click(screen.getByRole("button", { name: "Review T2" }));
    expect(onReview).toHaveBeenCalledWith("T2");
    expect(onOpen).toHaveBeenCalledTimes(1);
  });

  it("filters as you type and says when nothing matches", () => {
    render(<TasksScreen client={none()} board={board(state)} onOpen={vi.fn()} onReview={vi.fn()} />);
    const box = screen.getByLabelText("Filter tasks");
    fireEvent.change(box, { target: { value: "t4" } });
    expect(screen.getByText("Title of T4")).toBeDefined();
    expect(screen.queryByText("Title of T3")).toBeNull();
    fireEvent.change(box, { target: { value: "zzz" } });
    expect(screen.getByText("No tasks match “zzz”.")).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "× Clear" }));
    expect(screen.getByText("Title of T3")).toBeDefined();
  });

  it("a chip shows one status flat, and More holds the rest", () => {
    render(<TasksScreen client={none()} board={board(state)} onOpen={vi.fn()} onReview={vi.fn()} />);
    fireEvent.click(within(screen.getByRole("group", { name: "Filter by status" })).getByRole("button", { name: /^Working/ }));
    expect(screen.getByText("Title of T3")).toBeDefined();
    expect(screen.queryByText("Title of T4")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "More ⌄" }));
    const more = screen.getByRole("list", { name: "More statuses" });
    fireEvent.click(within(more).getByRole("button", { name: /To do/ }));
    expect(screen.getByText("Title of T4")).toBeDefined();
  });

  it("folds a heading, and opens Done", () => {
    render(<TasksScreen client={none()} board={board(state)} onOpen={vi.fn()} onReview={vi.fn()} />);
    fireEvent.click(screen.getByRole("button", { name: /For you/ }));
    expect(screen.queryByText("Title of T1")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /1 done/ }));
    expect(screen.getByText("Title of T5")).toBeDefined();
  });
});

describe("TasksScreen verbs", () => {
  it.each([
    ["Retry", "task.retry", { status: "failed" }],
    ["Stop", "task.stop", {}],
  ] as const)("a refused %s says why, on the screen", async (label, kind, extra) => {
    const why = "path crates/shprd/tests overlaps task install-layout-source";
    const { api, calls } = scripted({ "POST /api/action": json(409, { code: "refused", message: why }) });
    render(<TasksScreen client={api} board={board(snapshot([task("T4", kind === "task.stop" ? "working" : "needs_you", { ...extra })]))} onOpen={vi.fn()} onReview={vi.fn()} />);
    fireEvent.click(screen.getByRole("button", { name: `${label} T4` }));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain(why));
    expect(calls.find((c) => c.method === "POST")?.body).toEqual({ kind, task: "T4" });
  });

  it("a task whose review rounds are spent offers no Accept anyway: the coordinator settles it (SHP-25)", () => {
    const { api } = scripted({});
    const spent = task("T4", "needs_you", {
      status: "failed",
      accept_anyway: true,
      spent_findings: ["major: shprd test finding (a.rs:2)"],
    });
    render(<TasksScreen client={api} board={board(snapshot([spent]))} onOpen={vi.fn()} onReview={vi.fn()} onDrop={vi.fn()} />);
    expect(screen.queryByRole("button", { name: /Accept/ })).toBeNull();
    expect(screen.queryByRole("button", { name: "Accept anyway T4" })).toBeNull();
  });

  it("Start posts the engine's verb and reads the board again", async () => {
    const { api, calls } = scripted({ "POST /api/action": json(200, { ok: true, seq: 5 }) });
    const reload = vi.fn(async () => undefined);
    render(
      <TasksScreen client={api} board={board(snapshot([task("T4", "to_do")]), { reload })} onOpen={vi.fn()} onReview={vi.fn()} />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Start T4" }));
    await waitFor(() => expect(reload).toHaveBeenCalled());
    expect(calls.find((c) => c.method === "POST")?.body).toEqual({ kind: "task.start", task: "T4" });
  });

  it("a Start refused for a stale password is sent again once the password is entered", async () => {
    let posts = 0;
    const { api, calls } = scripted({
      "POST /api/action": () => {
        posts += 1;
        return posts === 1 ? json(401, { code: "reauth", message: "enter your password again" }) : json(200, { ok: true, seq: 5 });
      },
    });
    const reload = vi.fn(async () => undefined);
    const props = { client: api, onOpen: vi.fn(), onReview: vi.fn() };
    const view = render(<TasksScreen {...props} board={board(snapshot([task("T4", "to_do")]), { reload })} reauthed={0} />);
    fireEvent.click(screen.getByRole("button", { name: "Start T4" }));
    await waitFor(() => expect(screen.getByRole("alert")).toBeDefined());
    expect(calls.filter((c) => c.method === "POST")).toHaveLength(1);
    view.rerender(<TasksScreen {...props} board={board(snapshot([task("T4", "to_do")]), { reload })} reauthed={1} />);
    await waitFor(() => expect(calls.filter((c) => c.method === "POST")).toHaveLength(2));
    expect(calls.filter((c) => c.method === "POST")[1]?.body).toEqual({ kind: "task.start", task: "T4" });
  });

  it("a Start whose password prompt was dismissed is not sent by a later login", async () => {
    let posts = 0;
    const { api, calls } = scripted({
      "POST /api/action": () => {
        posts += 1;
        return posts === 1 ? json(401, { code: "reauth", message: "enter your password again" }) : json(200, { ok: true, seq: 5 });
      },
    });
    const reload = vi.fn(async () => undefined);
    const props = { client: api, onOpen: vi.fn(), onReview: vi.fn() };
    const mk = (reauthed: number, reauthCancelled: number) => (
      <TasksScreen {...props} board={board(snapshot([task("T4", "to_do")]), { reload })} reauthed={reauthed} reauthCancelled={reauthCancelled} />
    );
    const view = render(mk(0, 0));
    fireEvent.click(screen.getByRole("button", { name: "Start T4" }));
    await waitFor(() => expect(screen.getByRole("alert")).toBeDefined());
    view.rerender(mk(0, 1));
    view.rerender(mk(1, 1));
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(calls.filter((c) => c.method === "POST")).toHaveLength(1);
  });

  it("a Start refused again after a dismissed prompt is sent once by the prompt's own login", async () => {
    let posts = 0;
    const { api, calls } = scripted({
      "POST /api/action": () => {
        posts += 1;
        return posts <= 2 ? json(401, { code: "reauth", message: "enter your password again" }) : json(200, { ok: true, seq: 5 });
      },
    });
    const reload = vi.fn(async () => undefined);
    const props = { client: api, onOpen: vi.fn(), onReview: vi.fn() };
    const mk = (reauthed: number, reauthCancelled: number) => (
      <TasksScreen {...props} board={board(snapshot([task("T4", "to_do")]), { reload })} reauthed={reauthed} reauthCancelled={reauthCancelled} />
    );
    const view = render(mk(0, 0));
    fireEvent.click(screen.getByRole("button", { name: "Start T4" }));
    await waitFor(() => expect(calls.filter((c) => c.method === "POST")).toHaveLength(1));
    view.rerender(mk(0, 1));
    fireEvent.click(screen.getByRole("button", { name: "Start T4" }));
    await waitFor(() => expect(calls.filter((c) => c.method === "POST")).toHaveLength(2));
    view.rerender(mk(1, 1));
    await waitFor(() => expect(calls.filter((c) => c.method === "POST")).toHaveLength(3));
    view.rerender(mk(2, 1));
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(calls.filter((c) => c.method === "POST")).toHaveLength(3);
  });

  it("a refusal is drawn where the person pressed", async () => {
    const { api } = scripted({
      "POST /api/action": json(409, { code: "conflict", message: "T4 is already started" }),
    });
    render(<TasksScreen client={api} board={board(snapshot([task("T4", "to_do")]))} onOpen={vi.fn()} onReview={vi.fn()} />);
    fireEvent.click(screen.getByRole("button", { name: "Start T4" }));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("T4 is already started"));
  });
});

describe("TasksScreen add a task", () => {
  it("says why it cannot be sent yet, then posts to /api/tasks", async () => {
    const { api, calls } = scripted({ "POST /api/tasks": json(200, { ok: true, seq: 6 }) });
    const reload = vi.fn(async () => undefined);
    render(<TasksScreen client={api} board={board(snapshot([]), { reload })} onOpen={vi.fn()} onReview={vi.fn()} />);
    fireEvent.click(screen.getByRole("button", { name: "Add a task" }));
    const form = screen.getByRole("form", { name: "New task" });
    expect(within(form).getByText("A task needs a title")).toBeDefined();
    fireEvent.change(within(form).getByLabelText("Title"), { target: { value: "Do it" } });
    fireEvent.change(within(form).getByLabelText("Paths it may change"), { target: { value: "crates/a, web" } });
    fireEvent.change(within(form).getByLabelText("What must be true when it is done"), { target: { value: "tests pass" } });
    fireEvent.click(within(form).getByRole("button", { name: /^Add and start/ }));
    await waitFor(() => expect(reload).toHaveBeenCalled());
    expect(calls.find((c) => c.method === "POST")?.body).toEqual({
      title: "Do it",
      scope: ["crates/a", "web"],
      acceptance: ["tests pass"],
      tags: [],
      skills: [],
      deps: [],
      start: true,
      mode: "code",
    });
    expect(screen.queryByRole("form", { name: "New task" })).toBeNull();
  });

  it("offers research and chat, which need no paths, and posts the mode", async () => {
    for (const mode of ["research", "chat"] as const) {
      const { api, calls } = scripted({ "POST /api/tasks": json(200, { ok: true, seq: 6 }) });
      const reload = vi.fn(async () => undefined);
      const view = render(<TasksScreen client={api} board={board(snapshot([]), { reload })} onOpen={vi.fn()} onReview={vi.fn()} />);
      fireEvent.click(screen.getByRole("button", { name: "Add a task" }));
      const form = screen.getByRole("form", { name: "New task" });
      const kind = within(form).getByLabelText("Kind of task") as HTMLSelectElement;
      expect(Array.from(kind.options).map((o) => o.value)).toEqual(["code", "research", "chat"]);
      fireEvent.change(kind, { target: { value: mode } });
      fireEvent.change(within(form).getByLabelText("Title"), { target: { value: "Look into it" } });
      fireEvent.change(within(form).getByLabelText("What must be true when it is done"), { target: { value: "we know" } });
      fireEvent.click(within(form).getByRole("button", { name: /^Add and start/ }));
      await waitFor(() => expect(reload).toHaveBeenCalled());
      expect(calls.find((c) => c.method === "POST")?.body).toMatchObject({ scope: [], mode });
      view.unmount();
    }
  });

  it("labels a research task's row", () => {
    const { api } = scripted({});
    render(
      <TasksScreen
        client={api}
        board={board(snapshot([task("T1", "working", { mode: "research" }), task("T2", "working")]))}
        onOpen={vi.fn()}
        onReview={vi.fn()}
      />,
    );
    expect(screen.getAllByText("Research")).toHaveLength(1);
  });

  it("adds and starts by default (button, Enter), and only adds from Add only and Ctrl+S, with the keys shown", async () => {
    for (const how of ["start", "only", "key"] as const) {
      const { api, calls } = scripted({ "POST /api/tasks": json(200, { ok: true, seq: 6 }) });
      const reload = vi.fn(async () => undefined);
      const tell = vi.fn();
      const view = render(<TasksScreen client={api} board={board(snapshot([]), { reload, tell })} onOpen={vi.fn()} onReview={vi.fn()} />);
      fireEvent.click(screen.getByRole("button", { name: "Add a task" }));
      const form = screen.getByRole("form", { name: "New task" });
      const primary = within(form).getByRole("button", { name: /Enter/ });
      expect(primary.textContent).toMatch(/^Add and start/);
      expect(primary.getAttribute("type")).toBe("submit");
      expect(within(form).getByRole("button", { name: /^Add only \(Ctrl\+S\)/ })).toBeDefined();
      fireEvent.change(within(form).getByLabelText("Title"), { target: { value: "Do it" } });
      fireEvent.change(within(form).getByLabelText("Paths it may change"), { target: { value: "web" } });
      fireEvent.change(within(form).getByLabelText("What must be true when it is done"), { target: { value: "tests pass" } });
      if (how === "start") {
        fireEvent.click(primary);
      } else if (how === "only") {
        fireEvent.click(within(form).getByRole("button", { name: /^Add only/ }));
      } else {
        fireEvent.keyDown(within(form).getByLabelText("Title"), { key: "s", ctrlKey: true });
      }
      await waitFor(() => expect(reload).toHaveBeenCalled());
      expect((calls.find((c) => c.method === "POST")?.body as { start: boolean }).start).toBe(how === "start");
      // The toast says which: the same words whichever way the task was added.
      expect(tell).toHaveBeenCalledWith(
        expect.objectContaining({ title: expect.stringContaining(how === "start" ? "Added and started" : "Added, waiting for Start") }),
      );
      view.unmount();
    }
  });

  function fillForm() {
    fireEvent.click(screen.getByRole("button", { name: "Add a task" }));
    const form = screen.getByRole("form", { name: "New task" });
    fireEvent.change(within(form).getByLabelText("Title"), { target: { value: "Do it" } });
    fireEvent.change(within(form).getByLabelText("Paths it may change"), { target: { value: "web" } });
    fireEvent.change(within(form).getByLabelText("What must be true when it is done"), { target: { value: "tests pass" } });
    fireEvent.click(within(form).getByRole("button", { name: /^Add and start/ }));
  }

  it("holds a task refused for a stale password, asks inline, and adds it once after the login (MD10)", async () => {
    let tries = 0;
    const { api, calls } = scripted({
      "POST /api/tasks": () => (++tries === 1 ? json(401, { code: "reauth", message: "enter your password again" }) : json(200, { ok: true, seq: 6 })),
      "POST /api/login": json(200, { ok: true }),
    });
    const fullPage = vi.fn();
    api.onReauth(fullPage);
    const reload = vi.fn(async () => undefined);
    render(<TasksScreen client={api} board={board(snapshot([]), { reload })} onOpen={vi.fn()} onReview={vi.fn()} />);
    fillForm();
    const field = await screen.findByLabelText("Your password");
    expect(fullPage).not.toHaveBeenCalled();
    fireEvent.change(field, { target: { value: "pw" } });
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    await waitFor(() => expect(reload).toHaveBeenCalled());
    expect(calls.filter((c) => c.url === "/api/tasks").length).toBe(2);
    expect(screen.queryByRole("form", { name: "New task" })).toBeNull();
  });

  it("drops the held task when the inline prompt is cancelled: nothing is added, the form keeps its words (MD10)", async () => {
    const { api, calls } = scripted({
      "POST /api/tasks": json(401, { code: "reauth", message: "enter your password again" }),
      "POST /api/login": json(200, { ok: true }),
    });
    render(<TasksScreen client={api} board={board(snapshot([]))} onOpen={vi.fn()} onReview={vi.fn()} />);
    fillForm();
    await screen.findByLabelText("Your password");
    const form = screen.getByRole("form", { name: "New task" });
    fireEvent.click(within(screen.getByRole("form", { name: "Enter your password again" })).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByLabelText("Your password")).toBeNull();
    await api.login("pw", false);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(calls.filter((c) => c.url === "/api/tasks").length).toBe(1);
    expect((within(form).getByLabelText("Title") as HTMLInputElement).value).toBe("Do it");
  });

  it("keeps the form and says what the service said when it refuses", async () => {
    const { api } = scripted({ "POST /api/tasks": json(400, { code: "bad_request", message: "scope escapes the repo" }) });
    render(<TasksScreen client={api} board={board(snapshot([]))} onOpen={vi.fn()} onReview={vi.fn()} />);
    fireEvent.click(screen.getByRole("button", { name: "Add a task" }));
    fireEvent.change(screen.getByLabelText("Title"), { target: { value: "x" } });
    fireEvent.change(screen.getByLabelText("Paths it may change"), { target: { value: "../out" } });
    fireEvent.change(screen.getByLabelText("What must be true when it is done"), { target: { value: "y" } });
    fireEvent.click(screen.getByRole("button", { name: /^Add and start/ }));
    await waitFor(() => expect(screen.getByText("scope escapes the repo")).toBeDefined());
    expect(screen.getByRole("form", { name: "New task" })).toBeDefined();
  });
});

describe("TasksScreen integration pull request", () => {
  const pr = {
    base: "main",
    branch: "integration/m1",
    landed: 2,
    url: "https://forge/pr/9",
    head: "abc1234def",
    summary: { tasks: ["T1", "T2"], reviewed: 2, overrides: 1, checks_passed: true },
  };

  it("summarises the pull request and sends run.approve_pr with the head it was checked at", async () => {
    const action = vi.fn(async () => ({ ok: true, seq: 7 }));
    const api = { ...none(), action } as never;
    const reload = vi.fn(async () => undefined);
    render(
      <TasksScreen client={api} board={board(snapshot([], { integration_pr: pr as never }), { reload })} onOpen={vi.fn()} onReview={vi.fn()} />,
    );
    const row = screen.getByText(/2 tasks landed on integration\/m1/).textContent ?? "";
    expect(row).toContain("2 of 2 reviewed");
    expect(row).toContain("1 override");
    expect(row).toContain("checks passed at abc1234");
    expect(screen.getByText(/merges without one/)).toBeDefined();
    expect(screen.getByRole("link", { name: "Open on GitHub" }).getAttribute("href")).toBe("https://forge/pr/9");
    fireEvent.click(screen.getByRole("button", { name: "Approve & merge" }));
    await waitFor(() => expect(action).toHaveBeenCalledWith({ kind: "run.approve_pr", head: "abc1234def" }));
    await waitFor(() => expect(reload).toHaveBeenCalled());
  });

  it("shows the refusal and offers no merge for a pull request with no checked head", () => {
    const api = { ...none(), action: vi.fn() } as never;
    render(
      <TasksScreen
        client={api}
        board={board(snapshot([], { integration_pr: { ...pr, head: undefined } as never }))}
        onOpen={vi.fn()}
        onReview={vi.fn()}
      />,
    );
    expect(screen.queryByRole("button", { name: "Approve & merge" })).toBeNull();
  });
});

describe("TasksScreen coordinator proposals", () => {
  /** SHP-30's case: a queued task (the server reads it Needs you) with an open propose-drop card. */
  const queued = () =>
    task("T1", "needs_you", { status: "queued", derived: { status: "needs_you", need: "asks", for_you: true, reason: "T1: run `drop`?" } });

  it("shows Confirm and Decline on a queued task's row, in For you, and Confirm answers the card", async () => {
    const answerAsk = vi.fn(async () => ({ ok: true }));
    const reload = vi.fn(async () => undefined);
    const api = { ...none(), answerAsk } as never;
    render(
      <TasksScreen
        client={api}
        board={board(snapshot([queued()], { asks: [proposeDrop("T1")] }), { reload })}
        onOpen={vi.fn()}
        onReview={vi.fn()}
      />,
    );
    const group = document.querySelector('[data-group="you"]');
    expect(group).not.toBeNull();
    expect(within(group as HTMLElement).getByRole("button", { name: "Decline T1" })).toBeDefined();
    expect(screen.queryByRole("button", { name: "Start T1" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Confirm T1" }));
    await waitFor(() => expect(answerAsk).toHaveBeenCalledWith({ task: "T1", ask: "propose-drop-1", answer: "confirm drop" }));
    await waitFor(() => expect(reload).toHaveBeenCalled());
  });

  it("Decline sends the card's own leave-it choice", async () => {
    const answerAsk = vi.fn(async () => ({ ok: true }));
    const api = { ...none(), answerAsk } as never;
    render(<TasksScreen client={api} board={board(snapshot([queued()], { asks: [proposeDrop("T1")] }))} onOpen={vi.fn()} onReview={vi.fn()} />);
    fireEvent.click(screen.getByRole("button", { name: "Decline T1" }));
    await waitFor(() => expect(answerAsk).toHaveBeenCalledWith({ task: "T1", ask: "propose-drop-1", answer: "leave it" }));
  });

  it("a Ready task whose Accept is recorded (read as Merging) offers no Accept", () => {
    const accepted = task("T2", "merging", {
      status: "passed",
      derived: { status: "merging", for_you: false, reason: "Accepted: waiting to land" },
    });
    render(<TasksScreen client={none()} board={board(snapshot([accepted]))} onOpen={vi.fn()} onReview={vi.fn()} />);
    expect(screen.queryByRole("button", { name: /Accept T2/ })).toBeNull();
    expect(screen.queryByRole("button", { name: /Review T2/ })).toBeNull();
  });
});
