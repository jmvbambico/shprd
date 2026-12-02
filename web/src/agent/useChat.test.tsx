// A read of a space the person left and came back to does not fold into the fresh chat (D42).

// @vitest-environment jsdom

import { act, renderHook, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import type { ApiClient } from "../api/client";
import type { ChatDto } from "../gen";
import { useChat } from "./useChat";

function page(space: string, text: string): ChatDto {
  return {
    space,
    program: null,
    session: "s1",
    messages: [{ role: "assistant", text, tools: [], at_ms: 1 }],
    cursor: "c1",
    more: false,
    older: null,
    note: null,
    question: null,
  } as unknown as ChatDto;
}

describe("useChat", () => {
  it("drops the first read of A when the person went A to B to A (D42)", async () => {
    const waiting: { space: string; resolve: (dto: ChatDto) => void }[] = [];
    const client = {
      chat: (space: string) => new Promise<ChatDto>((resolve) => waiting.push({ space, resolve })),
    } as unknown as ApiClient;
    const { result, rerender } = renderHook(({ space }) => useChat(client, space), { initialProps: { space: "A" } });
    rerender({ space: "B" });
    rerender({ space: "A" });
    // The reads, oldest first: A (stale), B, A (fresh).
    await waitFor(() => expect(waiting.length).toBe(3));
    await act(async () => waiting[0]?.resolve(page("A", "stale mid-cursor page")));
    expect(result.current.chat?.messages ?? []).toEqual([]);
    await act(async () => waiting[2]?.resolve(page("A", "fresh")));
    await waitFor(() => expect(result.current.chat?.messages.map((m) => m.text)).toEqual(["fresh"]));
  });
});
