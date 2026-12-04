// The settings hook's two races: a read answered after a newer write, and a write
// that died on the wire.

// @vitest-environment jsdom

import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { json, reads, row, scripted, settings } from "./testkit";
import { useSettings } from "./useSettings";

afterEach(cleanup);

const named = (title: string) => settings([row("roles.worker.title", title, "you")]);
const titleOf = (value: ReturnType<typeof settings> | null) =>
  value?.values.find((entry) => entry.key === "roles.worker.title")?.value;

describe("useSettings", () => {
  it("an old read answered after a newer write does not replace it", async () => {
    let release: (answer: Response) => void = () => undefined;
    let first = true;
    const { api } = scripted(
      reads({
        "GET /api/settings": () => {
          if (first) {
            first = false;
            return new Promise<Response>((resolve) => {
              release = resolve;
            });
          }
          return json(200, named("New"));
        },
        "PUT /api/settings": json(200, { outcome: "stored", settings: named("New") }),
      }),
    );
    const { result } = renderHook(() => useSettings(api));
    await act(async () => {
      await result.current.write("roles.worker.title", "New", false);
    });
    expect(titleOf(result.current.settings)).toBe("New");
    // The read sent before the write now answers, with the old words.
    await act(async () => {
      release(json(200, named("Old")));
    });
    await waitFor(() => expect(titleOf(result.current.settings)).toBe("New"));
  });

  it("a write that never got an answer is not undone as if it were refused", async () => {
    const puts: unknown[] = [];
    const { api, calls } = scripted(
      reads({
        "PUT /api/settings": (call) => {
          puts.push(call.body);
          if (puts.length === 2) {
            throw new TypeError("network down");
          }
          return json(200, { outcome: "stored", settings: named("A") });
        },
      }),
    );
    const { result } = renderHook(() => useSettings(api));
    await waitFor(() => expect(result.current.settings).not.toBeNull());
    let ok = true;
    await act(async () => {
      ok = await result.current.writeAll(
        [
          { key: "roles.worker.title", value: "A" },
          { key: "roles.worker.about", value: "B" },
        ],
        false,
      );
    });
    expect(ok).toBe(false);
    // Two writes were sent, and no third one that puts the first back.
    expect(calls.filter((call) => call.method === "PUT")).toHaveLength(2);
  });

  it("puts back a refused choice's earlier program switch as one write, the program first", async () => {
    const puts: unknown[] = [];
    const { api } = scripted(
      reads({
        "GET /api/settings": json(
          200,
          settings([
            row("roles.worker.agent", "claude", "you"),
            row("roles.worker.model", "sonnet", "you"),
          ]),
        ),
        "PUT /api/settings": (call) => {
          puts.push(call.body);
          const body = call.body as { key: string };
          return body.key === "roles.worker.agents"
            ? json(409, { code: "refused", message: "no" })
            : json(200, { outcome: "stored", settings: settings() });
        },
      }),
    );
    const { result } = renderHook(() => useSettings(api));
    await waitFor(() => expect(result.current.settings).not.toBeNull());
    await act(async () => {
      await result.current.writeAll(
        [
          { key: "roles.worker.model", value: null },
          { key: "roles.worker.agent", value: "codex" },
          { key: "roles.worker.agents", value: ["claude||||"] },
        ],
        false,
      );
    });
    expect(puts).toEqual([
      { key: "roles.worker.model", also: [{ key: "roles.worker.agent", value: "codex" }] },
      { key: "roles.worker.agents", value: ["claude||||"] },
      { key: "roles.worker.agent", value: "claude", also: [{ key: "roles.worker.model", value: "sonnet" }] },
    ]);
  });
});
