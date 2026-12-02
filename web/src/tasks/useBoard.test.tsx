// The shell's board reads (audit D44): one read in flight and one queued behind
// it, whatever the number of notices, and an unchanged board is a 304 that
// changes nothing drawn.

// @vitest-environment jsdom

import { act, renderHook, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import type { ApiClient, Socket, SocketHandlers } from "../api/client";
import type { ChangeDto, SnapshotDto } from "../gen";
import { useBoard } from "./useBoard";

function board(version: string, seq: number): SnapshotDto {
  return { version, seq, tasks: [], asks: [] } as unknown as SnapshotDto;
}

function fakeClient() {
  const sockets: SocketHandlers[] = [];
  const asked: (string | null)[] = [];
  const answers: ((value: SnapshotDto | null) => void)[] = [];
  const client = {
    state: () => {
      asked.push(null);
      return new Promise<SnapshotDto>((resolve) => answers.push(resolve as (value: SnapshotDto | null) => void));
    },
    stateSince: (since: string | null) => {
      asked.push(since);
      return new Promise<SnapshotDto | null>((resolve) => answers.push(resolve));
    },
    connect: (handlers: SocketHandlers): Socket => {
      sockets.push(handlers);
      return { send: () => undefined, close: () => undefined };
    },
    changes: () => new Promise<ChangeDto | null>(() => undefined),
  } as unknown as ApiClient;
  return { client, sockets, asked, answers };
}

describe("useBoard", () => {
  it("folds a burst of notices into one more read, and a 304 keeps the board drawn", async () => {
    const { client, sockets, asked, answers } = fakeClient();
    const { result } = renderHook(() => useBoard(client));
    expect(asked).toEqual([null]);
    await act(async () => answers[0]?.(board("v1", 1)));
    await waitFor(() => expect(result.current.phase).toBe("ready"));
    const drawn = result.current.state;

    act(() => {
      sockets[0]?.open?.();
      for (let seq = 2; seq < 12; seq += 1) sockets[0]?.change?.({ seq, events: [] });
    });
    // Ten notices: one read now, one queued.
    expect(asked).toEqual([null, "v1"]);
    await act(async () => answers[1]?.(null));
    await waitFor(() => expect(asked).toEqual([null, "v1", "v1"]));
    expect(result.current.state).toBe(drawn);
    await act(async () => answers[2]?.(board("v2", 11)));
    await waitFor(() => expect(result.current.state?.version).toBe("v2"));
    expect(asked).toHaveLength(3);
  });

  it("toasts no old news when a page opened during an outage reads its first board (ND8)", async () => {
    const calls: ((value: SnapshotDto | null) => void)[] = [];
    const rejects: ((error: unknown) => void)[] = [];
    const sockets: SocketHandlers[] = [];
    const client = {
      stateSince: () =>
        new Promise<SnapshotDto | null>((resolve, reject) => {
          calls.push(resolve);
          rejects.push(reject);
        }),
      connect: (handlers: SocketHandlers): Socket => {
        sockets.push(handlers);
        return { send: () => undefined, close: () => undefined };
      },
      changes: () => new Promise<ChangeDto | null>(() => undefined),
    } as unknown as ApiClient;
    const { result } = renderHook(() => useBoard(client));
    await act(async () => rejects[0]?.(new Error("down")));
    await waitFor(() => expect(result.current.error).not.toBeNull());
    // The service is back: the poll from 0 brings the whole log with one notice.
    const old = Array.from({ length: 3 }, (_, n) => ({ seq: n + 1, at_ms: 1, kind: "task_landed", task: `T${n}` }));
    act(() => {
      sockets[0]?.change?.({ seq: 3, events: old } as unknown as ChangeDto);
    });
    await act(async () => calls[1]?.({ ...board("v1", 200), tasks: [{ id: "T0", title: "x", status: "integrated", derived: {} }] } as unknown as SnapshotDto));
    await waitFor(() => expect(result.current.phase).toBe("ready"));
    expect(result.current.toasts).toEqual([]);
  });
});
