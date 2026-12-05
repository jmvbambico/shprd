// @vitest-environment jsdom

import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { json, scripted } from "../settings/testkit";
import { useDirectory } from "./useDirectory";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  Object.defineProperty(document, "visibilityState", { value: "visible", configurable: true });
});

function setVisibility(state: "visible" | "hidden") {
  Object.defineProperty(document, "visibilityState", { value: state, configurable: true });
  document.dispatchEvent(new Event("visibilitychange"));
}

describe("useDirectory", () => {
  it("polls the other spaces with ?since= and pauses while the tab is hidden", async () => {
    vi.useFakeTimers();
    let n = 0;
    const { api, calls } = scripted({
      "GET /api/repos": json(200, { repos: [] }),
      "GET /api/live-agents": () => {
        n += 1;
        return json(200, { repos: [], version: `v${n}` });
      },
    });
    renderHook(() => useDirectory(api, 1000));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10);
    });
    const live = () => calls.filter((call) => call.url.startsWith("/api/live-agents"));
    expect(live()).toHaveLength(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000);
    });
    expect(live()).toHaveLength(2);
    expect(live()[1]!.url).toBe("/api/live-agents?since=v1");

    setVisibility("hidden");
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(live()).toHaveLength(2);

    setVisibility("visible");
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10);
    });
    expect(live()).toHaveLength(3);
  });
});
