// A chat of 60+ messages follows its newest message to the end, new or streaming.

// @vitest-environment jsdom

import { cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ApiClient } from "../api/client";
import { ChatView } from "./ChatView";
import type { Chat } from "./chatModel";

const state = vi.hoisted(() => ({ chat: null as unknown }));

vi.mock("./useChat", () => ({
  useChat: () => ({
    loading: false,
    chat: state.chat,
    failure: null,
    refusal: null,
    sending: false,
    lastSent: "",
    send: async () => true,
    needsPassword: false,
    sendHeld: async () => true,
    dropHeld: () => undefined,
    retry: () => undefined,
    loadOlder: async () => undefined,
    loadingOlder: false,
    olderFailed: false,
    trimOlder: () => undefined,
  }),
}));

afterEach(cleanup);

function chatOf(count: number, lastText?: string): Chat {
  const messages = Array.from({ length: count }, (_, i) => ({
    role: i % 2 ? "assistant" : "user",
    text: `message ${i}`,
    tools: [],
    at_ms: 1000 + i,
  }));
  if (lastText !== undefined) {
    messages[count - 1] = { ...messages[count - 1]!, text: lastText };
  }
  return {
    space: "coordinator",
    program: "claude",
    session: "s1",
    messages,
    cursor: "c1",
    more: false,
    extended: false,
    older: null,
    note: null,
    delivery: null,
    question: null,
  } as unknown as Chat;
}

describe("ChatView follows the end of a long chat", () => {
  it("scrolls to the end for a new reply and for a reply that grows in place", () => {
    state.chat = chatOf(70, "a streaming reply that keeps its first words");
    const client = new ApiClient({ fetch: async () => new Response("{}") });
    const view = render(<ChatView client={client} space="coordinator" />);
    const scroller = view.container.querySelector(".chat-rows") as HTMLElement;
    let height = 5000;
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, get: () => height });
    Object.defineProperty(scroller, "clientHeight", { configurable: true, get: () => 500 });
    scroller.scrollTop = 0;
    // The same key, more text: the content got taller, the end stays in view.
    state.chat = chatOf(70, "a streaming reply that keeps its first words and then a good deal more");
    height = 5400;
    view.rerender(<ChatView client={client} space="coordinator" />);
    expect(scroller.scrollTop).toBe(5400);
    // A new reply below a full window.
    height = 5800;
    state.chat = chatOf(71);
    view.rerender(<ChatView client={client} space="coordinator" />);
    expect(scroller.scrollTop).toBe(5800);
  });
});
