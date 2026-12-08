// A chat of 60+ messages follows its newest message to the end, new or streaming.

// @vitest-environment jsdom

import { cleanup, fireEvent, render } from "@testing-library/react";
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

  it("stays at the end while one reply lands in several writes (tool row, then text, then more text)", () => {
    state.chat = chatOf(70);
    const client = new ApiClient({ fetch: async () => new Response("{}") });
    const view = render(<ChatView client={client} space="coordinator" />);
    const scroller = view.container.querySelector(".chat-rows") as HTMLElement;
    let height = 5000;
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, get: () => height });
    Object.defineProperty(scroller, "clientHeight", { configurable: true, get: () => 500 });
    scroller.scrollTop = 4500;
    fireEvent.scroll(scroller);
    const reply = (text: string, tools: number) => {
      const next = chatOf(71);
      next.messages[70] = { role: "assistant", text, tools: Array.from({ length: tools }, (_, i) => ({ name: "Bash", summary: `ls ${i}` })), at_ms: 9000 } as never;
      return next;
    };
    const writes: [string, number, number][] = [["", 1, 5100], ["Your paste got cut off.", 1, 5400], ["Your paste got cut off.\n\nTo finish:\n\n- one\n- two\n- three", 1, 5900]];
    for (const [text, tools, to] of writes) {
      height = to;
      state.chat = reply(text, tools);
      view.rerender(<ChatView client={client} space="coordinator" />);
      expect(scroller.scrollTop).toBe(to);
      // The browser reports the scroll the assignment made: a reading at the end keeps the chat following.
      fireEvent.scroll(scroller);
    }
  });

  it("SHP-303: a wheel-up lets go, later replies do not move the view, and the bottom follows again", () => {
    state.chat = chatOf(70);
    const client = new ApiClient({ fetch: async () => new Response("{}") });
    const view = render(<ChatView client={client} space="coordinator" />);
    const scroller = view.container.querySelector(".chat-rows") as HTMLElement;
    let height = 5000;
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, get: () => height });
    Object.defineProperty(scroller, "clientHeight", { configurable: true, get: () => 500 });
    scroller.scrollTop = 4500;
    fireEvent.scroll(scroller);
    // Layout under a following chat (content taller, offset unchanged) is not the person leaving.
    height = 5600;
    fireEvent.scroll(scroller);
    expect(scroller.scrollTop).toBe(5600);
    // The person wheels up and scrolls.
    fireEvent.wheel(scroller, { deltaY: -80 });
    scroller.scrollTop = 3000;
    fireEvent.scroll(scroller);
    for (let n = 71; n <= 73; n += 1) {
      height += 700;
      state.chat = chatOf(n);
      view.rerender(<ChatView client={client} space="coordinator" />);
      expect(scroller.scrollTop).toBe(3000);
    }
    // Back at the bottom: following again.
    scroller.scrollTop = height - 500;
    fireEvent.scroll(scroller);
    height += 700;
    state.chat = chatOf(74);
    view.rerender(<ChatView client={client} space="coordinator" />);
    expect(scroller.scrollTop).toBe(height);
  });

  it("SHP-303: a scroll key on the focusable scroller lets go", () => {
    state.chat = chatOf(70);
    const client = new ApiClient({ fetch: async () => new Response("{}") });
    const view = render(<ChatView client={client} space="coordinator" />);
    const scroller = view.container.querySelector(".chat-rows") as HTMLElement;
    expect(scroller.getAttribute("tabindex")).toBe("0");
    let height = 5000;
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, get: () => height });
    Object.defineProperty(scroller, "clientHeight", { configurable: true, get: () => 500 });
    scroller.scrollTop = 4500;
    fireEvent.scroll(scroller);
    fireEvent.keyDown(scroller, { key: "PageUp" });
    scroller.scrollTop = 3000;
    fireEvent.scroll(scroller);
    height += 700;
    state.chat = chatOf(71);
    view.rerender(<ChatView client={client} space="coordinator" />);
    expect(scroller.scrollTop).toBe(3000);
  });

  it("SHP-303: a press on the scrollbar released outside the scroller does not stay a grab", () => {
    state.chat = chatOf(70);
    const client = new ApiClient({ fetch: async () => new Response("{}") });
    const view = render(<ChatView client={client} space="coordinator" />);
    const scroller = view.container.querySelector(".chat-rows") as HTMLElement;
    let height = 5000;
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, get: () => height });
    Object.defineProperty(scroller, "clientHeight", { configurable: true, get: () => 500 });
    scroller.scrollTop = 4500;
    fireEvent.scroll(scroller);
    fireEvent.pointerDown(scroller);
    // The release lands outside the scroller (on the window).
    fireEvent.pointerUp(document.body);
    // Layout grows under a following chat: it goes back to the end, not let go.
    height = 5600;
    fireEvent.scroll(scroller);
    expect(scroller.scrollTop).toBe(5600);
  });
});
