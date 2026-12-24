// The Remote page's states: loading, a service without the route, an error, the
// tunnel off and on, the masked link, the QR, the refusal a public tunnel gets
// without a password, the sessions and their revoke, and logging out.

// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { RemotePage } from "./RemotePage";
import { json, refusal, scripted, SESSIONS, tunnelOff, tunnelOn } from "./testkit";

afterEach(cleanup);

function open(routes: Parameters<typeof scripted>[0]) {
  const kit = scripted(routes);
  const onSignedOut = vi.fn();
  render(<RemotePage client={kit.api} onSignedOut={onSignedOut} />);
  return { ...kit, onSignedOut };
}

describe("RemotePage: states", () => {
  it("says it is reading", () => {
    open({
      "GET /api/tunnels": new Promise<Response>(() => undefined) as unknown as Response,
      "GET /api/sessions": new Promise<Response>(() => undefined) as unknown as Response,
    });
    expect(screen.getByText("Reading the tunnel…")).toBeDefined();
    expect(screen.getByText("Reading the devices…")).toBeDefined();
  });

  it("degrades to 'not available' on a 404, without an error", async () => {
    open({});
    expect(await screen.findByText("Tunnels are not available on this service.")).toBeDefined();
    expect(await screen.findByText(/signed-in devices is not available/)).toBeDefined();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByRole("button", { name: "Log out" })).toBeDefined();
  });

  it("shows a failure as it is", async () => {
    open({
      "GET /api/tunnels": refusal(502, "internal", "the tunnel record is unreadable"),
      "GET /api/sessions": json(200, { sessions: [] }),
    });
    expect((await screen.findByRole("alert")).textContent).toBe("the tunnel record is unreadable");
    expect(await screen.findByText(/No devices yet/)).toBeDefined();
  });
});

describe("RemotePage: the tunnel", () => {
  it("offers the providers and starts the one picked", async () => {
    const { calls } = open({
      "GET /api/tunnels": json(200, tunnelOff()),
      "GET /api/sessions": json(200, SESSIONS),
      "POST /api/tunnels/start": json(200, tunnelOn()),
    });
    expect(await screen.findByText("Off")).toBeDefined();
    const select = screen.getByRole("button", { name: "Provider" });
    expect(select.textContent).toContain("Default (local)");
    fireEvent.click(select);
    expect(screen.getAllByRole("option").map((option) => option.textContent?.replace("✓", "").trim())).toEqual([
      "Default (local)",
      "Cloudflared",
      "Ngrok",
      "Tailscale",
      "Tunnl",
    ]);
    fireEvent.click(screen.getByRole("option", { name: "Cloudflared" }));
    fireEvent.click(screen.getByRole("button", { name: "Start tunnel" }));
    expect(await screen.findByText(/^On · cloudflared/)).toBeDefined();
    expect(calls.find((c) => c.url === "/api/tunnels/start")?.body).toEqual({ provider: "cloudflared" });
  });

  it("says in plain words that the default needs a login password, and what it opens", async () => {
    open({
      "GET /api/tunnels": json(200, tunnelOff({ password_set: false })),
      "GET /api/sessions": json(200, { sessions: [] }),
    });
    await screen.findByText("Off");
    expect(screen.getByText(/local network address, so a phone on the same network can use it/)).toBeDefined();
    expect(screen.getByText(/It needs a login password first/)).toBeDefined();
  });

  it("shows the server's refusal when a public tunnel has no password", async () => {
    const words = "a public tunnel needs a login password; run `shprd web password set`";
    open({
      "GET /api/tunnels": json(200, tunnelOff({ password_set: false })),
      "GET /api/sessions": json(200, { sessions: [] }),
      "POST /api/tunnels/start": refusal(409, "refused", words),
    });
    await screen.findByText("Off");
    fireEvent.click(screen.getByRole("button", { name: "Provider" }));
    fireEvent.click(screen.getByRole("option", { name: "Cloudflared" }));
    expect(screen.getByText(/Cloudflared needs a login password first/)).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Start tunnel" }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain(words);
    expect(screen.getByText("Off")).toBeDefined();
  });

  it("masks the link, opens the QR only on its own click, and confirms Stop", async () => {
    const { calls } = open({
      "GET /api/tunnels": json(200, tunnelOn({ version: "cloudflared version 2026.12.0 (built 2026-12-01)", at: Date.now() / 1000 - 14 * 60 })),
      "GET /api/sessions": json(200, { sessions: [] }),
      "POST /api/tunnels/stop": json(200, tunnelOff()),
    });
    const link = await screen.findByText(/••••••/);
    expect(link.textContent).not.toContain("quiet-river");
    expect(document.body.textContent).not.toContain("quiet-river-1234");
    expect(screen.getByText(/Anyone with this link reaches the login page/)).toBeDefined();
    expect(screen.getByText("cloudflared 2026.12.0 · started 14 min ago")).toBeDefined();
    expect(document.body.textContent).not.toContain("cloudflared cloudflared");
    for (const name of ["Reveal", "Copy", "Show QR"]) {
      const button = screen.getByRole("button", { name });
      expect(button.textContent).toBe("");
      expect(button.getAttribute("title")).toBe(name);
      expect(button.querySelector("svg")).not.toBeNull();
    }
    fireEvent.click(screen.getByRole("button", { name: "Reveal" }));
    expect(screen.getByText("https://quiet-river-1234.trycloudflare.com")).toBeDefined();
    // Reveal never opens the QR.
    expect(screen.queryByRole("img", { name: "QR code for the link" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Show QR" }));
    const qr = screen.getByRole("img", { name: "QR code for the link" }) as HTMLImageElement;
    expect(qr.src.startsWith("data:image/svg+xml")).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Hide QR" }));
    expect(screen.queryByRole("img", { name: "QR code for the link" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Hide" }));
    expect(document.body.textContent).not.toContain("quiet-river-1234");
    // Stop asks first and calls nothing until confirmed.
    fireEvent.click(screen.getByRole("button", { name: "Stop tunnel" }));
    expect(screen.getByText("Stop the tunnel? This page will stop working.")).toBeDefined();
    expect(calls.some((c) => c.url === "/api/tunnels/stop")).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByText(/This page will stop working/)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Stop tunnel" }));
    fireEvent.click(within(screen.getByRole("alertdialog")).getByRole("button", { name: "Stop tunnel" }));
    expect(await screen.findByText("Off")).toBeDefined();
    expect(calls.some((c) => c.url === "/api/tunnels/stop")).toBe(true);
  });

  it("copies while masked and says Copied for two seconds", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    open({
      "GET /api/tunnels": json(200, tunnelOn()),
      "GET /api/sessions": json(200, { sessions: [] }),
    });
    await screen.findByText(/••••••/);
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      await act(async () => {
        fireEvent.click(screen.getByRole("button", { name: "Copy" }));
      });
      expect(writeText).toHaveBeenCalledWith("https://quiet-river-1234.trycloudflare.com");
      expect(screen.getByRole("button", { name: "Copied" })).toBeDefined();
      expect(document.body.textContent).not.toContain("quiet-river-1234");
      act(() => {
        vi.advanceTimersByTime(2100);
      });
      expect(screen.getByRole("button", { name: "Copy" })).toBeDefined();
    } finally {
      vi.useRealTimers();
    }
  });

  it("closes the QR by itself after 60 seconds", async () => {
    open({
      "GET /api/tunnels": json(200, tunnelOn()),
      "GET /api/sessions": json(200, { sessions: [] }),
    });
    await screen.findByText(/••••••/);
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      fireEvent.click(screen.getByRole("button", { name: "Show QR" }));
      expect(screen.getByRole("img", { name: "QR code for the link" })).toBeDefined();
      act(() => {
        vi.advanceTimersByTime(60_100);
      });
      expect(screen.queryByRole("img", { name: "QR code for the link" })).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("hides the QR and the link when a later read brings a new link", async () => {
    let n = 0;
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    try {
      open({
        "GET /api/tunnels": () =>
          json(200, tunnelOn({ link: n++ === 0 ? "https://one-1.trycloudflare.com" : "https://two-2.trycloudflare.com" })),
        "GET /api/sessions": json(200, { sessions: [] }),
      });
      await screen.findByText(/••••••/);
      fireEvent.click(screen.getByRole("button", { name: "Show QR" }));
      expect(screen.getByRole("img", { name: "QR code for the link" })).toBeDefined();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(15_100);
      });
      await waitFor(() => expect(screen.getByText("The link changed. Show it again.")).toBeDefined());
      expect(screen.queryByRole("img", { name: "QR code for the link" })).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("shows the heading pill for off, and Failed with a Try again for an ended run", async () => {
    open({
      "GET /api/tunnels": json(200, tunnelOff({ why: "cloudflared exited: no network" })),
      "GET /api/sessions": json(200, { sessions: [] }),
    });
    expect(await screen.findByText("Failed")).toBeDefined();
    expect(screen.getByRole("button", { name: "Try again" })).toBeDefined();
  });

  it("has no password form: the section reads 'Set on the desktop'", async () => {
    open({
      "GET /api/tunnels": json(200, tunnelOff()),
      "GET /api/sessions": json(200, { sessions: [] }),
    });
    expect(await screen.findByText("Set on the desktop")).toBeDefined();
    expect(document.querySelector('input[type="password"]')).toBeNull();
  });

  it("is 'Not checked' when a later read fails, with Check again", async () => {
    let n = 0;
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    try {
      open({
        "GET /api/tunnels": () => (n++ === 0 ? json(200, tunnelOn()) : refusal(502, "internal", "down")),
        "GET /api/sessions": json(200, { sessions: [] }),
      });
      await screen.findByText(/••••••/);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(15_100);
      });
      await waitFor(() => expect(screen.getByText(/^Not checked · last seen/)).toBeDefined());
      expect(screen.getByRole("button", { name: "Check again" })).toBeDefined();
      expect((screen.getByRole("button", { name: "Copy" }) as HTMLButtonElement).disabled).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it("says why there is no tunnel when the last one ended badly", async () => {
    open({
      "GET /api/tunnels": json(200, tunnelOff({ why: "cloudflared exited: no network" })),
      "GET /api/sessions": json(200, { sessions: [] }),
    });
    expect(await screen.findByText("cloudflared exited: no network")).toBeDefined();
  });
});

describe("RemotePage: sessions and logout", () => {
  it("lists devices, marks this one, and revokes another", async () => {
    let revoked = false;
    const { calls } = open({
      "GET /api/tunnels": json(200, tunnelOff()),
      "GET /api/sessions": () =>
        json(200, revoked ? { ...SESSIONS, sessions: SESSIONS.sessions.slice(1) } : SESSIONS),
      "DELETE /api/sessions/aaaaaaaaaaaa": () => {
        revoked = true;
        return json(200, { ok: true, revoked: true });
      },
    });
    const phone = await screen.findByText("phone · Safari");
    expect(phone).toBeDefined();
    expect(screen.getByText("this device")).toBeDefined();
    expect(screen.getByText("remembered")).toBeDefined();
    expect(screen.getAllByText(/^Last seen/)).toHaveLength(2);
    fireEvent.click(screen.getByRole("button", { name: "Revoke phone · Safari (aaaaaaaaaaaa)" }));
    await waitFor(() => expect(screen.queryByText("phone · Safari")).toBeNull());
    expect(calls.some((c) => c.method === "DELETE" && c.url === "/api/sessions/aaaaaaaaaaaa")).toBe(true);
    expect(screen.getByText("desktop · Firefox")).toBeDefined();
  });

  it("signs the app out at once when this device's own session is revoked", async () => {
    const { onSignedOut } = open({
      "GET /api/tunnels": json(200, tunnelOff()),
      "GET /api/sessions": json(200, SESSIONS),
      "DELETE /api/sessions/bbbbbbbbbbbb": json(200, { ok: true, revoked: true }),
    });
    fireEvent.click(await screen.findByRole("button", { name: /Revoke desktop · Firefox/ }));
    await waitFor(() => expect(onSignedOut).toHaveBeenCalled());
  });

  it("shows the refusal when the password has to be entered again", async () => {
    open({
      "GET /api/tunnels": json(200, tunnelOff()),
      "GET /api/sessions": json(200, SESSIONS),
      "DELETE /api/sessions/aaaaaaaaaaaa": refusal(401, "reauth", "enter your password again"),
    });
    fireEvent.click(await screen.findByRole("button", { name: /Revoke phone/ }));
    expect((await screen.findByRole("alert")).textContent).toContain("enter your password again");
    expect(screen.getByText("phone · Safari")).toBeDefined();
  });

  it("logs out and tells the app", async () => {
    const { onSignedOut, calls } = open({
      "GET /api/tunnels": json(200, tunnelOff()),
      "GET /api/sessions": json(200, SESSIONS),
      "POST /api/logout": json(200, { ok: true, revoked: true }),
    });
    fireEvent.click(await screen.findByRole("button", { name: "Log out" }));
    await waitFor(() => expect(onSignedOut).toHaveBeenCalled());
    expect(calls.some((c) => c.url === "/api/logout")).toBe(true);
  });
});
