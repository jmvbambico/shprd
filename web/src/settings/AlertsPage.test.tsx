// The Alerts page: the Sounds switch reads `sounds.enabled` (on by default) and
// writes it to the person's own layer; the web plays nothing.

// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { AlertsPage } from "./AlertsPage";
import { soundsOn } from "./model";
import { row, settings } from "./testkit";
import type { SettingsState } from "./useSettings";

afterEach(cleanup);

function stateOf(values: ReturnType<typeof settings>, write = vi.fn(async () => true)) {
  return { settings: values, failure: null, writing: null, write } as unknown as SettingsState;
}

describe("AlertsPage", () => {
  it("is on when the service says nothing, and off when it says false", () => {
    expect(soundsOn(settings())).toBe(true);
    expect(soundsOn(settings([row("sounds.enabled", false, "you")]))).toBe(false);
    expect(soundsOn(null)).toBe(true);
  });

  it("shows the switch on and writes false to the person's layer when flipped", () => {
    const write = vi.fn(async () => true);
    render(<AlertsPage state={stateOf(settings([row("sounds.enabled", true)]), write)} />);
    const toggle = screen.getByRole("switch", { name: "Sounds" });
    expect(toggle.getAttribute("aria-checked")).toBe("true");
    fireEvent.click(toggle);
    expect(write).toHaveBeenCalledWith("sounds.enabled", false, false);
  });

  it("turns back on from off, and has no Play button", () => {
    const write = vi.fn(async () => true);
    render(<AlertsPage state={stateOf(settings([row("sounds.enabled", false, "you")]), write)} />);
    fireEvent.click(screen.getByRole("switch", { name: "Sounds" }));
    expect(write).toHaveBeenCalledWith("sounds.enabled", true, false);
    expect(screen.queryByText(/Play/)).toBeNull();
  });
});
