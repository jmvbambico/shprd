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
});
