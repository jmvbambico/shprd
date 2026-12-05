// The Updates page: a newer release with What's new, up to date, a failed check
// that is never "Up to date", Check now, and an Auto-update switch that is shown
// but cannot be changed from here.

// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import type { UpdatesDto } from "../gen";
import { checkedLine, headline, UpdatesPage } from "./UpdatesPage";
import { json, refusal, scripted } from "./testkit";

afterEach(cleanup);

const NOW = 1_800_000_000;
const NEWER: UpdatesDto = {
  installed: "0.1.0",
  latest: "0.2.0",
  available: true,
  notes_url: "https://github.com/jmvbambico/shprd/releases/tag/v0.2.0",
  checked_at_ms: (NOW - 300) * 1000,
  check_ok: true,
  auto: false,
  note: "Auto-update is off. Turn it on in Settings > Updates to upgrade by itself.",
};

function open(routes: Parameters<typeof scripted>[0]) {
  const kit = scripted(routes);
  render(<UpdatesPage client={kit.api} />);
  return kit;
}

describe("UpdatesPage: words", () => {
  it("names each state", () => {
    expect(headline(NEWER)).toBe("shprd 0.2.0 is available");
    expect(headline({ ...NEWER, available: false, latest: "0.1.0" })).toBe("Up to date");
    expect(headline({ installed: "0.1.0", available: false, auto: false, check_ok: false })).toBe("Could not check");
    expect(headline({ installed: "0.1.0", available: false, auto: false })).toBe("Not checked yet");
    expect(checkedLine(NEWER, NOW)).toBe("Last checked 5 min ago");
    expect(checkedLine({ ...NEWER, check_ok: false, checked_at_ms: (NOW - 7200) * 1000 }, NOW)).toBe(
      "Could not check 2 h ago",
    );
  });
});

describe("UpdatesPage: the page", () => {
  it("shows the version, the new release, What's new and the read-only switch", async () => {
    open({ "GET /api/updates": json(200, NEWER) });
    expect(await screen.findByText("shprd 0.2.0 is available")).toBeDefined();
    expect(screen.getByText("0.1.0")).toBeDefined();
    const link = screen.getByRole("link", { name: "What’s new" });
    expect(link.getAttribute("href")).toBe(NEWER.notes_url);
    expect(screen.getByText(/Auto-update is off/)).toBeDefined();
    const toggle = screen.getByRole("switch", { name: "Auto-update" });
    expect((toggle as HTMLButtonElement).disabled).toBe(true);
    expect(toggle.getAttribute("aria-checked")).toBe("false");
    expect(screen.getByText(/Set on the desktop/)).toBeDefined();
  });

  it("says Up to date with no What's new", async () => {
    open({
      "GET /api/updates": json(200, { ...NEWER, available: false, latest: "0.1.0", notes_url: undefined, note: undefined }),
    });
    expect(await screen.findByText("Up to date")).toBeDefined();
    expect(screen.queryByRole("link", { name: "What’s new" })).toBeNull();
  });

  it("says Could not check, with the reason, and never Up to date", async () => {
    open({
      "GET /api/updates": json(200, {
        installed: "0.1.0",
        available: false,
        auto: true,
        check_ok: false,
        checked_at_ms: 1000,
        error: "GitHub could not be reached: offline",
      }),
    });
    expect(await screen.findByText("Could not check")).toBeDefined();
    expect(screen.getByText("GitHub could not be reached: offline")).toBeDefined();
    expect(screen.queryByText("Up to date")).toBeNull();
    expect(screen.getByRole("switch", { name: "Auto-update" }).getAttribute("aria-checked")).toBe("true");
  });

  it("Check now asks the service and shows what it found", async () => {
    const { calls } = open({
      "GET /api/updates": json(200, { installed: "0.1.0", available: false, auto: false }),
      "POST /api/updates/check": json(200, NEWER),
    });
    expect(await screen.findByText("Not checked yet", { selector: ".srow-title" })).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Check now" }));
    expect(await screen.findByText("shprd 0.2.0 is available")).toBeDefined();
    expect(calls.some((c) => c.method === "POST" && c.url === "/api/updates/check")).toBe(true);
    expect(calls.filter((c) => c.method === "PUT")).toEqual([]);
  });

  it("says when the service has no such route, and shows a failure as it is", async () => {
    open({});
    expect(await screen.findByText("Updates are not available on this service.")).toBeDefined();
    cleanup();
    open({ "GET /api/updates": refusal(500, "internal", "the record is unreadable") });
    expect((await screen.findByRole("alert")).textContent).toBe("the record is unreadable");
  });
});
