// A settings box, a prompt or a role name refused for a stale password: it stays
// unsaved, goes again on Enter after a plain failure, and is sent after the login.

// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { SettingsDialog } from "./SettingsDialog";
import { json, prompt, reads, refusal, scripted, settings } from "./testkit";

afterEach(cleanup);

const STORED = json(200, { outcome: "stored", settings: settings() });
const puts = (calls: Array<{ method: string; body?: unknown }>) => calls.filter((c) => c.method === "PUT");

/** Answers the first PUT with `first`, later ones with a stored reply. */
function once(first: () => Response, path = "PUT /api/settings") {
  let n = 0;
  return { [path]: () => (n++ === 0 ? first() : STORED.clone()) };
}

function open(routes: Parameters<typeof scripted>[0]) {
  const kit = scripted(routes);
  render(<SettingsDialog client={kit.api} onClose={vi.fn()} onSignedOut={vi.fn()} />);
  return kit;
}

describe("settings writes refused for a stale password", () => {
  it("a refused box write, then a login, stores the text", async () => {
    const kit = open(
      reads({
        ...once(() => refusal(401, "reauth", "enter your password again")),
        "POST /api/login": json(200, { ok: true }),
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Tasks" }));
    const line = await screen.findByLabelText("Archive branches as");
    fireEvent.focus(line);
    fireEvent.change(line, { target: { value: "archive/" } });
    fireEvent.blur(line);
    await waitFor(() => expect(puts(kit.calls)).toHaveLength(1));
    await kit.api.login("pw", false);
    await waitFor(() => expect(puts(kit.calls)).toHaveLength(2));
    expect(puts(kit.calls)[1]?.body).toEqual({ key: "tasks.archive_namespace", value: "archive/" });
  });

  it("pressing Enter again after a plain failure sends again", async () => {
    const kit = open(reads(once(() => refusal(400, "bad_request", "nope"))));
    fireEvent.click(screen.getByRole("button", { name: "Tasks" }));
    const line = await screen.findByLabelText("Archive branches as");
    fireEvent.focus(line);
    fireEvent.change(line, { target: { value: "archive/" } });
    fireEvent.keyDown(line, { key: "Enter" });
    await waitFor(() => expect(puts(kit.calls)).toHaveLength(1));
    await screen.findByRole("alert");
    fireEvent.keyDown(line, { key: "Enter" });
    await waitFor(() => expect(puts(kit.calls)).toHaveLength(2));
  });

  it("a dismissed password prompt drops the held write", async () => {
    const kit = open(
      reads({ ...once(() => refusal(401, "reauth", "enter your password again")), "POST /api/login": json(200, { ok: true }) }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Tasks" }));
    const line = await screen.findByLabelText("Archive branches as");
    fireEvent.focus(line);
    fireEvent.change(line, { target: { value: "archive/" } });
    fireEvent.blur(line);
    await waitFor(() => expect(puts(kit.calls)).toHaveLength(1), { timeout: 10_000 });
    kit.api.dismissReauth();
    await kit.api.login("pw", false);
    // The login has resolved and its listeners ran; flush React, then nothing was resent.
    await act(async () => {});
    expect(puts(kit.calls)).toHaveLength(1);
  });

  it("a refused prompt autosave is sent after the login", async () => {
    const kit = open(
      reads({
        "GET /api/prompts/worker": json(200, prompt("worker", "a")),
        ...once(() => refusal(401, "reauth", "enter your password again"), "PUT /api/prompts/worker"),
        "POST /api/login": json(200, { ok: true }),
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Prompts" }));
    fireEvent.click(await screen.findByRole("button", { name: "Edit Worker" }));
    const box = await screen.findByLabelText("Prompt worker");
    fireEvent.change(box, { target: { value: "typed" } });
    fireEvent.blur(box);
    await waitFor(() => expect(puts(kit.calls)).toHaveLength(1));
    await kit.api.login("pw", false);
    await waitFor(() => expect(puts(kit.calls)).toHaveLength(2));
    expect(puts(kit.calls)[1]?.body).toEqual({ text: "typed" });
  });

  it("a refused rename keeps the field open and is sent after the login", async () => {
    const kit = open(
      reads({
        ...once(() => refusal(401, "reauth", "enter your password again")),
        "POST /api/login": json(200, { ok: true }),
      }),
    );
    const worker = await screen.findByRole("region", { name: "Worker (s)" });
    fireEvent.click(within(worker).getByRole("button", { name: "Rename Worker (s)" }));
    const box = within(worker).getByLabelText("Worker (s) name");
    fireEvent.change(box, { target: { value: "Dev" } });
    fireEvent.blur(box);
    await waitFor(() => expect(puts(kit.calls)).toHaveLength(1));
    expect(within(worker).queryByLabelText("Worker (s) name")).not.toBeNull();
    await kit.api.login("pw", false);
    await waitFor(() => expect(puts(kit.calls)).toHaveLength(2));
    expect(puts(kit.calls)[1]?.body).toEqual({ key: "roles.worker.title", value: "Dev" });
  });
});
