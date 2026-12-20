// The chat's states: loading, empty, data, error; and a turn sent.

// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { json, refusal, scripted, type Answer } from "../settings/testkit";
import { ANSWER_GRACE_MS, ChatView } from "./ChatView";
import { excerptOf, plainText, splitQuote, withQuote } from "./chatModel";

afterEach(cleanup);

/** The real setTimeout, kept before any test fakes it. */
const realTimeout = globalThis.setTimeout.bind(globalThis);

/** A change feed that never answers, so the screen's own reads are all there is. */
const QUIET: Answer = () => new Promise<Response>(() => undefined);

/** The page on the first read; later reads (with a cursor) find nothing new, as the service answers. */
function firstRead(page: Record<string, unknown>) {
  return (call: { url: string }) => json(200, call.url.includes("since=") ? chatPage() : page);
}

function chatPage(over: Record<string, unknown> = {}) {
  return {
    space: "coordinator",
    program: "claude",
    session: "s1",
    messages: [],
    cursor: "c1",
    more: false,
    note: null,
    ...over,
  };
}

describe("ChatView: the terminal's question", () => {
  const option = (label: string, extra: Record<string, string> = {}) => ({ label, description: "", preview: "", ...extra });
  const question = {
    id: "q1",
    questions: [{ header: "Pick", question: "Which one?", options: [option("First"), option("Second")], multi_select: false }],
  };
  const three = {
    id: "q3",
    questions: [
      { header: "Host", question: "Which host?", options: [option("Fly", { description: "edge" }), option("Render")], multi_select: false },
      {
        header: "Extras",
        question: "Which extras?",
        options: [option("Logs", { preview: "$ logs --tail" }), option("Metrics"), option("Alerts")],
        multi_select: true,
      },
      { header: "Region", question: "Which region?", options: [option("eu"), option("us")], multi_select: false },
    ],
  };
  const answerReply = json(200, { space: "coordinator", answered: true });

  it("draws every question of a dialog as a card with its options, descriptions and previews", async () => {
    const { api } = scripted({
      "GET /api/chat": json(200, chatPage({ question: three })),
      "GET /api/changes": QUIET,
    });
    render(<ChatView client={api} space="coordinator" />);
    await screen.findByText("Which host?");
    expect(screen.getByText("Which extras?")).toBeTruthy();
    expect(screen.getByText("Which region?")).toBeTruthy();
    expect(within(screen.getByTestId("chat-question")).getAllByRole("region").length).toBe(3);
    expect(screen.getByText("edge")).toBeTruthy();
    expect(screen.getByText("$ logs --tail")).toBeTruthy();
    expect(screen.getAllByRole("checkbox").length).toBe(3);
    expect(screen.getAllByRole("radio").length).toBe(4);
    expect(screen.getAllByPlaceholderText("Or type your own answer").length).toBe(3);
    expect(screen.getByTestId("chat-question").textContent).not.toMatch(/in the terminal/);
  });

  it("sends the answers of a three-question dialog together, given in any order, with ticks and words", async () => {
    const { api, calls } = scripted({
      "GET /api/chat": json(200, chatPage({ question: three })),
      "GET /api/changes": QUIET,
      "POST /api/chat/answer": answerReply,
    });
    render(<ChatView client={api} space="coordinator" />);
    await screen.findByText("Which host?");
    const send = () => screen.getByRole("button", { name: /Send answers/ });
    // The last question first, then the ticks, then the first.
    fireEvent.change(screen.getByLabelText("Your own answer to question 3"), { target: { value: "ap-south" } });
    fireEvent.click(screen.getByRole("checkbox", { name: /Alerts/ }));
    fireEvent.click(screen.getByRole("checkbox", { name: /Logs/ }));
    fireEvent.click(send());
    expect(screen.getByText(/Answer question 1 first/)).toBeTruthy();
    expect(calls.some((c) => c.method === "POST")).toBe(false);
    fireEvent.click(screen.getByRole("radio", { name: /Render/ }));
    expect(send().textContent).toContain("3 of 3");
    fireEvent.click(send());
    await screen.findByText(/Sent, waiting for the agent/);
    expect(calls.find((c) => c.method === "POST")?.body).toEqual({
      space: "coordinator",
      id: "q3",
      answers: [{ options: [2] }, { options: [1, 3] }, { options: [], text: "ap-south" }],
    });
  });

  it("answers a lone pick-one question with the press of an option", async () => {
    const { api, calls } = scripted({
      "GET /api/chat": json(200, chatPage({ question })),
      "GET /api/changes": QUIET,
      "POST /api/chat/answer": answerReply,
    });
    render(<ChatView client={api} space="coordinator" />);
    fireEvent.click(await screen.findByRole("radio", { name: /Second/ }));
    await screen.findByText(/Sent, waiting for the agent/);
    expect(calls.find((c) => c.method === "POST")?.body).toEqual({ space: "coordinator", id: "q1", answers: [{ options: [2] }] });
  });

  it("counts options from 1: the first sends 1", async () => {
    const { api, calls } = scripted({
      "GET /api/chat": json(200, chatPage({ question })),
      "GET /api/changes": QUIET,
      "POST /api/chat/answer": answerReply,
    });
    render(<ChatView client={api} space="coordinator" />);
    fireEvent.click(await screen.findByRole("radio", { name: /First/ }));
    await screen.findByText(/Sent, waiting for the agent/);
    expect(calls.find((c) => c.method === "POST")?.body).toEqual({ space: "coordinator", id: "q1", answers: [{ options: [1] }] });
  });

  it("takes a typed answer to a lone question", async () => {
    const { api, calls } = scripted({
      "GET /api/chat": json(200, chatPage({ question })),
      "GET /api/changes": QUIET,
      "POST /api/chat/answer": answerReply,
    });
    render(<ChatView client={api} space="coordinator" />);
    fireEvent.change(await screen.findByLabelText("Your own answer"), { target: { value: " third one " } });
    fireEvent.click(screen.getByRole("button", { name: "Send answer" }));
    await screen.findByText(/Sent, waiting for the agent/);
    expect(calls.find((c) => c.method === "POST")?.body).toEqual({ space: "coordinator", id: "q1", answers: [{ options: [], text: "third one" }] });
  });

  it("holds a dialog answer refused for a stale password and sends it once after the login (MS5)", async () => {
    let tries = 0;
    const { api, calls } = scripted({
      "GET /api/chat": json(200, chatPage({ question })),
      "GET /api/changes": QUIET,
      "POST /api/chat/answer": () =>
        ++tries === 1 ? refusal(401, "reauth", "enter your password again") : json(200, { space: "coordinator", answered: true }),
      "POST /api/login": json(200, { ok: true }),
    });
    const fullPage = vi.fn();
    api.onReauth(fullPage);
    render(<ChatView client={api} space="coordinator" />);
    fireEvent.click(await screen.findByRole("radio", { name: /Second/ }));
    const field = await screen.findByLabelText("Your password");
    expect(fullPage).not.toHaveBeenCalled();
    fireEvent.change(field, { target: { value: "pw" } });
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    await screen.findByText(/Sent, waiting for the agent/);
    const posts = calls.filter((c) => c.method === "POST" && c.url === "/api/chat/answer");
    expect(posts.length).toBe(2);
    expect(posts[1]?.body).toEqual({ space: "coordinator", id: "q1", answers: [{ options: [2] }] });
  });

  it("keeps every card and what was picked, with one line saying why, when the answer did not go through", async () => {
    const { api } = scripted({
      "GET /api/chat": json(200, chatPage({ question: three })),
      "GET /api/changes": QUIET,
      "POST /api/chat/answer": refusal(409, "conflict", "the question has moved on"),
    });
    render(<ChatView client={api} space="coordinator" />);
    await screen.findByText("Which host?");
    fireEvent.click(screen.getByRole("radio", { name: /Fly/ }));
    fireEvent.click(screen.getByRole("checkbox", { name: /Metrics/ }));
    fireEvent.click(screen.getByRole("radio", { name: /us/ }));
    fireEvent.click(screen.getByRole("button", { name: /Send answers/ }));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("the question has moved on"));
    expect(within(screen.getByTestId("chat-question")).getAllByRole("region").length).toBe(3);
    expect((screen.getByRole("radio", { name: /Fly/ }) as HTMLInputElement).checked).toBe(true);
    expect((screen.getByRole("checkbox", { name: /Metrics/ }) as HTMLInputElement).checked).toBe(true);
    expect((screen.getByRole("button", { name: /Send answers/ }) as HTMLButtonElement).disabled).toBe(false);
  });

  it("draws the cards again when the record still shows the dialog after the grace", async () => {
    const { api } = scripted({
      "GET /api/chat": () => json(200, chatPage({ question })),
      "GET /api/changes": QUIET,
      "POST /api/chat/answer": answerReply,
    });
    render(<ChatView client={api} space="coordinator" />);
    const second = await screen.findByRole("radio", { name: /Second/ }, { timeout: 10_000 });
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    const armed = vi.spyOn(globalThis, "setTimeout");
    try {
      fireEvent.click(second);
      for (let i = 0; i < 5000 && armed.mock.calls.filter((c) => c[1] === ANSWER_GRACE_MS).length < 1; i++) {
        await new Promise<void>((resolve) => realTimeout(resolve, 0));
        await act(async () => {
          await vi.advanceTimersByTimeAsync(0);
        });
      }
      expect(screen.getByText(/Sent, waiting for the agent/)).toBeTruthy();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(ANSWER_GRACE_MS + 10);
      });
      expect(screen.queryByText(/Sent, waiting for the agent/)).toBeNull();
      expect((screen.getByRole("radio", { name: /Second/ }) as HTMLInputElement).disabled).toBe(false);
    } finally {
      armed.mockRestore();
      vi.useRealTimers();
    }
  });
});

describe("ChatView", () => {
  it("says it is reading, before the first page", () => {
    const { api } = scripted({ "GET /api/chat": () => new Promise<Response>(() => undefined), "GET /api/changes": QUIET });
    render(<ChatView client={api} space="coordinator" />);
    expect(screen.getByRole("status").textContent).toContain("Reading the conversation");
  });

  it("shows the coordinator's empty words and the service's note", async () => {
    const { api } = scripted({
      "GET /api/chat": json(200, chatPage({ note: "claude has not written a session for /work yet" })),
      "GET /api/changes": QUIET,
    });
    render(<ChatView client={api} space="coordinator" />);
    await screen.findByText("No messages yet");
    expect(screen.getByText("The coordinator plans the work and keeps you posted.")).toBeDefined();
    expect(screen.getByText("claude has not written a session for /work yet")).toBeDefined();
  });

  it("uses the task words for a task's empty chat", async () => {
    const { api } = scripted({
      "GET /api/chat": json(200, chatPage({ space: "T1" })),
      "GET /api/changes": QUIET,
    });
    render(<ChatView client={api} space="T1" />);
    await screen.findByText("The agent's conversation shows here as it writes it.");
  });

  it("draws both sides, markdown safely, tool calls and the start marker", async () => {
    const { api } = scripted({
      "GET /api/chat": firstRead(
        chatPage({
          messages: [
            { role: "user", text: "run the tests", tools: [], at_ms: Date.UTC(2026, 10, 18, 9, 0) },
            {
              role: "assistant",
              text: "**All green.** <img src=x onerror=alert(1)> [docs](javascript:alert(1))",
              tools: [{ name: "Bash", summary: "cargo test" }],
              at_ms: null,
            },
          ],
        }),
      ),
      "GET /api/changes": QUIET,
    });
    const { container } = render(<ChatView client={api} space="coordinator" />);
    await screen.findByText("Start of conversation");
    const rows = container.querySelectorAll(".chat-row");
    expect(rows).toHaveLength(2);
    expect(rows[0]?.getAttribute("data-from")).toBe("you");
    expect(rows[1]?.getAttribute("data-from")).toBe("agent");
    expect(container.querySelector("strong")?.textContent).toBe("All green.");
    expect(container.querySelector("img")).toBeNull();
    expect(container.querySelector("a[href]")).toBeNull();
    expect(screen.getByText("→ Bash · cargo test")).toBeDefined();
  });

  it("draws a sent message with files as one bubble: the words and a chip per file, no Claude or shprd plumbing", async () => {
    const dir = "/Users/x/repo/.shprd/attachments/1796483719315-1/";
    const { api } = scripted({
      "GET /api/chat": firstRead(
        chatPage({
          messages: [
            // What the reader hands over for the recorded Claude turns (`crates/shprd-agents/tests/fixtures/claude-attachments`).
            { role: "user", text: "leftover repo space can't be deleted", tools: [], at_ms: null, attachments: [`${dir}1-Screenshot_2026-12-05_at_10.15.03_PM.png`] },
            { role: "user", text: "", tools: [], at_ms: null, attachments: [`${dir}1-a.png`, `${dir}2-b.png`] },
          ],
        }),
      ),
      "GET /api/changes": QUIET,
    });
    const { container } = render(<ChatView client={api} space="coordinator" />);
    await screen.findByText("Start of conversation");
    expect(container.querySelectorAll(".chat-row")).toHaveLength(2);
    const first = container.querySelectorAll(".chat-bubble")[0];
    expect(first?.textContent).toContain("leftover repo space can't be deleted");
    expect(first?.querySelectorAll(".chat-file")).toHaveLength(1);
    expect(first?.textContent).toContain("Screenshot_2026-12-05_at_10.15.03_PM.png");
    expect(container.querySelectorAll(".chat-bubble")[1]?.querySelectorAll(".chat-file")).toHaveLength(2);
    expect(container.textContent).not.toMatch(/\[Image|Attached file|open it with your file tools/);
  });

  it("folds a long reply under Show more", async () => {
    const long = Array.from({ length: 40 }, (_, i) => `line ${i}`).join("\n\n");
    const { api } = scripted({
      "GET /api/chat": json(200, chatPage({ messages: [{ role: "assistant", text: long, tools: [], at_ms: 5 }] })),
      "GET /api/changes": QUIET,
    });
    render(<ChatView client={api} space="coordinator" />);
    const more = await screen.findByRole("button", { name: "Show more" });
    fireEvent.click(more);
    expect(screen.getByRole("button", { name: "Show less" })).toBeDefined();
  });

  it("shows a failed read with a way to try again, keeping nothing false", async () => {
    let calls = 0;
    const { api } = scripted({
      "GET /api/chat": () => {
        calls += 1;
        return calls === 1 ? refusal(500, "internal", "the transcript could not be read") : json(200, chatPage());
      },
      "GET /api/changes": QUIET,
    });
    render(<ChatView client={api} space="coordinator" />);
    await screen.findByText(/the transcript could not be read/);
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await screen.findByText("No messages yet");
  });

  it("sends the composer's words with Enter and clears it", async () => {
    const { api, calls } = scripted({
      "GET /api/chat": json(200, chatPage()),
      "POST /api/chat": json(200, { space: "coordinator", sent: true }),
      "GET /api/changes": QUIET,
    });
    render(<ChatView client={api} space="coordinator" />);
    const box = (await screen.findByPlaceholderText("Message the coordinator")) as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "  status?  " } });
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(box.value).toBe(""));
    const post = calls.find((call) => call.method === "POST");
    expect(post?.body).toEqual({ space: "coordinator", text: "status?" });
  });

  it("keeps the words and says why when a send is refused", async () => {
    const { api } = scripted({
      "GET /api/chat": json(200, chatPage()),
      "POST /api/chat": refusal(409, "refused", "no open tab for task T1. Nothing was sent"),
      "GET /api/changes": QUIET,
    });
    render(<ChatView client={api} space="T1" />);
    const box = (await screen.findByPlaceholderText("Message the agent")) as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "hello" } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await screen.findByText(/Nothing was sent/);
    expect(box.value).toBe("hello");
  });

  it("holds a line refused for a stale password, asks inline, and sends it once after the login (MD10)", async () => {
    let tries = 0;
    const { api, calls } = scripted({
      "GET /api/chat": json(200, chatPage()),
      "POST /api/chat": () => (++tries === 1 ? refusal(401, "reauth", "enter your password again") : json(200, { space: "coordinator", sent: true })),
      "POST /api/login": json(200, { ok: true }),
      "GET /api/changes": QUIET,
    });
    const fullPage = vi.fn();
    api.onReauth(fullPage);
    render(<ChatView client={api} space="coordinator" />);
    const box = (await screen.findByPlaceholderText("Message the coordinator")) as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "status?" } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    const field = await screen.findByLabelText("Your password");
    expect(fullPage).not.toHaveBeenCalled();
    expect(box.value).toBe("status?");
    fireEvent.change(field, { target: { value: "pw" } });
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    await waitFor(() => expect(box.value).toBe(""));
    expect(calls.filter((c) => c.method === "POST" && c.url === "/api/chat").length).toBe(2);
    expect(screen.queryByLabelText("Your password")).toBeNull();
  });

  it("drops the held line when the inline prompt is cancelled: nothing is sent, the words stay (MD10)", async () => {
    const { api, calls } = scripted({
      "GET /api/chat": json(200, chatPage()),
      "POST /api/chat": refusal(401, "reauth", "enter your password again"),
      "POST /api/login": json(200, { ok: true }),
      "GET /api/changes": QUIET,
    });
    render(<ChatView client={api} space="coordinator" />);
    const box = (await screen.findByPlaceholderText("Message the coordinator")) as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "status?" } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await screen.findByLabelText("Your password");
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByLabelText("Your password")).toBeNull();
    await api.login("pw", false);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(calls.filter((c) => c.method === "POST" && c.url === "/api/chat").length).toBe(1);
    expect(box.value).toBe("status?");
  });

  it("does not send an empty message", async () => {
    const { api, calls } = scripted({ "GET /api/chat": json(200, chatPage()), "GET /api/changes": QUIET });
    render(<ChatView client={api} space="coordinator" />);
    await screen.findByText("No messages yet");
    const send = screen.getByRole("button", { name: "Send" }) as HTMLButtonElement;
    expect(send.disabled).toBe(true);
    expect(calls.some((call) => call.method === "POST")).toBe(false);
  });

  it("starts over when the space changes", async () => {
    const { api, calls } = scripted({
      "GET /api/chat": (call) =>
        json(200, chatPage({ space: call.url.includes("T2") ? "T2" : "coordinator", messages: call.url.includes("T2") ? [{ role: "assistant", text: "in T2", tools: [], at_ms: 1 }] : [] })),
      "GET /api/changes": QUIET,
    });
    const { rerender } = render(<ChatView client={api} space="coordinator" />);
    await screen.findByText("No messages yet");
    rerender(<ChatView client={api} space="T2" />);
    await screen.findByText("in T2");
    // The new space's first read asks from the start, not from the old cursor.
    const asked = calls.filter((call) => call.url.includes("T2"));
    expect(asked[0]?.url).not.toContain("since=");
  });
});

describe("ChatView: reply to a message (SHP-7)", () => {
  const page = chatPage({
    messages: [
      { role: "assistant", text: "The build is\nfinished and green.", tools: [], at_ms: null },
      { role: "user", text: "> Coordinator: older note\n\nthanks, ship it", tools: [], at_ms: null, attachments: ["/r/.shprd/attachments/1/1-a.png"] },
    ],
  });

  it("gives every bubble a Reply button with an accessible label", async () => {
    const { api } = scripted({ "GET /api/chat": firstRead(page), "GET /api/changes": QUIET });
    render(<ChatView client={api} space="coordinator" />);
    await screen.findByText("Start of conversation");
    expect(screen.getAllByRole("button", { name: "Reply" })).toHaveLength(2);
  });

  it("puts a quote strip above the composer, clicking scrolls to the original, × and Esc cancel it", async () => {
    const { api } = scripted({ "GET /api/chat": firstRead(page), "GET /api/changes": QUIET });
    const { container } = render(<ChatView client={api} space="coordinator" />);
    await screen.findByText("Start of conversation");
    const scroll = vi.fn();
    Element.prototype.scrollIntoView = scroll;
    fireEvent.click(screen.getAllByRole("button", { name: "Reply" })[0]!);
    const strip = screen.getByTestId("chat-quote");
    expect(strip.textContent).toContain("the coordinator");
    expect(strip.textContent).toContain("The build is finished and green.");
    fireEvent.click(screen.getByRole("button", { name: /show the message/ }));
    expect(scroll).toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Cancel reply" }));
    expect(screen.queryByTestId("chat-quote")).toBeNull();
    fireEvent.click(screen.getAllByRole("button", { name: "Reply" })[0]!);
    fireEvent.keyDown(screen.getByPlaceholderText("Message the coordinator"), { key: "Escape" });
    expect(container.querySelector(".chat-quote")).toBeNull();
  });

  it("sends the quote as a '> ' block before the words, and clears the strip", async () => {
    const { api, calls } = scripted({
      "GET /api/chat": firstRead(page),
      "POST /api/chat": json(200, { space: "coordinator", sent: true }),
      "GET /api/changes": QUIET,
    });
    render(<ChatView client={api} space="coordinator" />);
    await screen.findByText("Start of conversation");
    fireEvent.click(screen.getAllByRole("button", { name: "Reply" })[0]!);
    const box = screen.getByPlaceholderText("Message the coordinator") as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "great" } });
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(box.value).toBe(""));
    expect(calls.find((call) => call.method === "POST")?.body).toEqual({
      space: "coordinator",
      text: "> the coordinator: The build is finished and green.\n\ngreat",
    });
    expect(screen.queryByTestId("chat-quote")).toBeNull();
  });

  it("draws a sent quote compactly above the words, once, next to the files", async () => {
    const { api } = scripted({ "GET /api/chat": firstRead(page), "GET /api/changes": QUIET });
    const { container } = render(<ChatView client={api} space="coordinator" />);
    await screen.findByText("Start of conversation");
    const mineBubble = container.querySelectorAll(".chat-bubble")[1]!;
    expect(mineBubble.querySelectorAll("[data-testid='chat-quoted']")).toHaveLength(1);
    expect(mineBubble.textContent).toContain("older note");
    expect(mineBubble.querySelector(".md")?.textContent?.trim()).toBe("thanks, ship it");
    expect(mineBubble.querySelectorAll(".chat-file")).toHaveLength(1);
  });
});

describe("splitQuote and withQuote", () => {
  it("round-trips and leaves ordinary messages alone", () => {
    const text = withQuote({ author: "You", excerpt: "hi there", key: "k" }, "yes");
    expect(text).toBe("> You: hi there\n\nyes");
    expect(splitQuote(text)).toEqual({ quote: { author: "You", excerpt: "hi there" }, body: "yes" });
    expect(splitQuote("plain words")).toEqual({ quote: null, body: "plain words" });
    expect(splitQuote("> not closed\nby a blank line")).toEqual({ quote: null, body: "> not closed\nby a blank line" });
  });
});

describe("a quote shows plain text", () => {
  const md = "**Changed now:**\n\n- **Review rounds**\n- `code` and [a link](http://x)\n\n# Head\n\n| a | b |\n|---|---|\n| 1 | 2 |";
  it("strips markdown markers and joins lines", () => {
    expect(plainText("**Changed now:**\n- **Review rounds**")).toBe("Changed now: Review rounds");
    expect(plainText("before\n---\nafter")).toBe("before after");
    expect(plainText("a\n***\n___\n- - -\nb")).toBe("a b");
    expect(excerptOf(md)).toBe("Changed now: Review rounds code and a link Head a b 1 2");
  });
  it("cleans a quote already sent with markers", () => {
    expect(splitQuote("> the coordinator: **Changed now:** - **Review rounds**\n\nok").quote).toEqual({
      author: "the coordinator",
      excerpt: "Changed now: Review rounds",
    });
  });
});

describe("ChatView: a late delivery failure (QD4)", () => {
  it("shows the failure in a chat that has messages and puts the sent words back", async () => {
    let page = chatPage({ messages: [{ role: "assistant", text: "hello there", tools: [], at_ms: 1 }] });
    const { api } = scripted({
      "GET /api/chat": () => json(200, page),
      "GET /api/changes": QUIET,
      "POST /api/chat": () => json(200, { space: "coordinator", sent: true }),
    });
    render(<ChatView client={api} space="coordinator" />);
    await screen.findByText("hello there");
    const box = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "my words" } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(box.value).toBe(""));
    page = chatPage({
      messages: [{ role: "assistant", text: "hello there", tools: [], at_ms: 1 }],
      failure: "The agent never got your message.",
    });
    fireEvent.focus(window);
    document.dispatchEvent(new Event("visibilitychange"));
    expect(await screen.findByText(/The agent never got your message/)).toBeTruthy();
    await waitFor(() => expect(box.value).toBe("my words"));
  });
});

describe("ChatView: earlier pages", () => {
  const msgs = (from: number, to: number) =>
    Array.from({ length: to - from }, (_, i) => ({ role: "assistant", text: `m${from + i}`, tools: [], at_ms: 1000 + from + i }));
  const atTop = (el: Element) => {
    Object.defineProperty(el, "scrollTop", { configurable: true, writable: true, value: 0 });
    fireEvent.scroll(el);
  };

  it("draws each fetched page and keeps going from the top: two pages in a row", async () => {
    const { api, calls } = scripted({
      "GET /api/chat": (call) => {
        const url = new URL(call.url, "http://x");
        const before = url.searchParams.get("before");
        if (before === "o1") {
          return json(200, chatPage({ messages: msgs(20, 40), older: "o2" }));
        }
        if (before === "o2") {
          return json(200, chatPage({ messages: msgs(0, 20), older: null }));
        }
        return json(200, url.searchParams.has("since") ? chatPage() : chatPage({ messages: msgs(40, 70), older: "o1" }));
      },
      "GET /api/changes": QUIET,
    });
    const { container } = render(<ChatView client={api} space="coordinator" />);
    await screen.findByText("m69");
    const scroller = container.querySelector(".chat-rows") as HTMLElement;
    // The reader is at scrollTop 0 from the start: the first page is asked for without a scroll.
    await waitFor(() => expect(container.querySelectorAll("article").length).toBe(50));
    expect(screen.getByText("m20")).toBeTruthy();
    // Still at the top, no scroll back down: the next page is asked for and drawn.
    atTop(scroller);
    await waitFor(() => expect(container.querySelectorAll("article").length).toBe(70));
    expect(screen.getByText("m0")).toBeTruthy();
    const asked = calls.filter((c) => c.url.includes("before=")).map((c) => new URL(c.url, "http://x").searchParams.get("before"));
    expect(asked).toEqual(["o1", "o2"]);
  });

  it("offers Retry when an earlier page did not load, and does not loop", async () => {
    let tries = 0;
    const { api } = scripted({
      "GET /api/chat": (call) => {
        const url = new URL(call.url, "http://x");
        if (url.searchParams.has("before")) {
          tries += 1;
          return tries === 1 ? refusal(500, "boom", "down") : json(200, chatPage({ messages: msgs(0, 5), older: null }));
        }
        return json(200, url.searchParams.has("since") ? chatPage() : chatPage({ messages: msgs(5, 10), older: "o1" }));
      },
      "GET /api/changes": QUIET,
    });
    const { container } = render(<ChatView client={api} space="coordinator" />);
    await screen.findByText("m9");
    atTop(container.querySelector(".chat-rows") as HTMLElement);
    const retry = await screen.findByRole("button", { name: "Retry" });
    await new Promise((r) => realTimeout(r, 50));
    expect(tries).toBe(1);
    fireEvent.click(retry);
    await waitFor(() => expect(container.querySelectorAll("article").length).toBe(10));
    expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
  });

  it("clears a failed-earlier-page notice when the space changes", async () => {
    const { api } = scripted({
      "GET /api/chat": (call) => {
        const url = new URL(call.url, "http://x");
        if (url.searchParams.has("before")) {
          return refusal(500, "boom", "down");
        }
        const other = url.searchParams.get("space") === "other";
        return json(200, url.searchParams.has("since") ? chatPage() : chatPage({ messages: msgs(5, 10), older: other ? null : "o1" }));
      },
      "GET /api/changes": QUIET,
    });
    const { container, rerender } = render(<ChatView client={api} space="coordinator" />);
    await screen.findByText("m9");
    atTop(container.querySelector(".chat-rows") as HTMLElement);
    await screen.findByRole("button", { name: "Retry" });
    rerender(<ChatView client={api} space="other" />);
    await waitFor(() => expect(screen.queryByRole("button", { name: "Retry" })).toBeNull());
  });
});
