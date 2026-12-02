// The page's one change feed (audit D44): every screen that follows the run
// shares one socket, told the same notice once each.

import { describe, expect, it, vi } from "vitest";

import type { ChangeDto } from "../gen";

import type { Socket, SocketHandlers } from "./client";
import type { LiveClient } from "./live";
import { listen } from "./useLive";

function fakeClient() {
  const sockets: { handlers: SocketHandlers; closed: boolean }[] = [];
  const client: LiveClient = {
    connect: (handlers): Socket => {
      const entry = { handlers, closed: false };
      sockets.push(entry);
      return {
        send: () => undefined,
        close: () => {
          entry.closed = true;
        },
      };
    },
    changes: () => new Promise<ChangeDto | null>(() => undefined),
  };
  return { client, sockets };
}

describe("the shared feed", () => {
  it("opens one socket for every screen and closes it when the last one leaves", () => {
    const { client, sockets } = fakeClient();
    const board = vi.fn();
    const chat = vi.fn();
    const links: boolean[] = [];
    const stopBoard = listen(client, { refresh: board, onLink: (up) => links.push(up) });
    sockets[0]?.handlers.open?.();
    const stopChat = listen(client, { refresh: chat, onLink: (up) => links.push(up) });
    expect(sockets).toHaveLength(1);
    expect(links).toEqual([true, true]);

    sockets[0]?.handlers.change?.({ seq: 3, events: [] });
    expect(board).toHaveBeenCalledTimes(1);
    expect(chat).toHaveBeenCalledTimes(1);

    stopChat();
    expect(sockets[0]?.closed).toBe(false);
    sockets[0]?.handlers.change?.({ seq: 4, events: [] });
    expect(chat).toHaveBeenCalledTimes(1);
    expect(board).toHaveBeenCalledTimes(2);

    stopBoard();
    expect(sockets[0]?.closed).toBe(true);
    // A screen that comes back opens a new one.
    const again = listen(client, { refresh: vi.fn() });
    expect(sockets).toHaveLength(2);
    again();
  });

  it("keeps one feed per client", () => {
    const one = fakeClient();
    const two = fakeClient();
    const stops = [listen(one.client, { refresh: vi.fn() }), listen(two.client, { refresh: vi.fn() })];
    expect(one.sockets).toHaveLength(1);
    expect(two.sockets).toHaveLength(1);
    for (const stop of stops) stop();
  });
});
