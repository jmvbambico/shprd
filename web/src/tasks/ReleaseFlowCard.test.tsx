// The release-flow card: what the docs said, and one click to use it or keep the settings.
// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { ApiClient } from "../api/client";
import { ReleaseFlowCard, flowParts } from "./ReleaseFlowCard";

const flow = { source: "CONTRIBUTING.md", target: "develop", sync: "rebase", checks: ["build", "lint"] };

afterEach(cleanup);

describe("ReleaseFlowCard", () => {
  it("words each detected part", () => {
    expect(flowParts(flow)).toEqual(["Work lands on develop", "Sync by rebase", "Checks: build, lint"]);
    expect(flowParts({ source: "", checks: [] })).toEqual([]);
  });

  it("confirms with one click and reloads the board", async () => {
    const answerReleaseFlow = vi.fn().mockResolvedValue({});
    const onAnswered = vi.fn().mockResolvedValue(undefined);
    render(<ReleaseFlowCard client={{ answerReleaseFlow } as unknown as ApiClient} flow={flow} onAnswered={onAnswered} />);
    expect(screen.getByText(/CONTRIBUTING.md describes how this repository releases/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Use this" }));
    await waitFor(() => expect(onAnswered).toHaveBeenCalled());
    expect(answerReleaseFlow).toHaveBeenCalledWith("confirm", { inlineReauth: true });
  });

  it("keeps the settings on Keep my settings", async () => {
    const answerReleaseFlow = vi.fn().mockResolvedValue({});
    render(
      <ReleaseFlowCard client={{ answerReleaseFlow } as unknown as ApiClient} flow={flow} onAnswered={vi.fn().mockResolvedValue(undefined)} />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Keep my settings" }));
    await waitFor(() => expect(answerReleaseFlow).toHaveBeenCalledWith("dismiss", { inlineReauth: true }));
  });
});
