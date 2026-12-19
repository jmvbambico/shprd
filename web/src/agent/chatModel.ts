// Reading a chat: the pure half of the chat screen.
//
// The service reads the agent's own record and answers a page and a cursor
// (`GET /api/chat`), so the page never parses a transcript: it folds the pages
// together and draws them. These are the same rules, in the same words, as the
// Herdr window's chat (`host/herdr-desktop/mods/lib/chat.js`, ported here; the
// original of those is Shepherdr's `mods/chat/main.js` and `core/chat-view.js`,
// MIT, commit a3f327a, see THIRD_PARTY_NOTICES.md).

import type { Card } from "../tasks/asks";
import type { ChatDto, ChatMessageDto, ChatQuestionDto, ChatSendDto } from "../gen";

/** How many messages a screen keeps. */
export const KEEP = 200;

/** The space shown when none was picked: the coordinator's. */
export const COORDINATOR = "coordinator";

/** Shepherdr's fixed words for the timeline. */
export const WORDS = {
  top: "Start of conversation",
  showMore: "Show more",
  showLess: "Show less",
  emptyTitle: "No messages yet",
  emptyTask: "The agent's conversation shows here as it writes it.",
  emptyCoordinator: "The coordinator plans the work and keeps you posted.",
} as const;

/** A reply folds when it would run past this many lines, to the first [`FOLD`]. */
export const FOLD = 20;
/** See [`FOLD`]. */
export const FOLD_TALL = 28;
/** About how many characters fit on a line, for the line estimate. */
export const LINE_CHARS = 64;

/** What the screen holds of one space's conversation. */
export interface Chat {
  space: string;
  program: string | null;
  session: string | null;
  messages: ChatMessageDto[];
  cursor: string;
  more: boolean;
  /** Where to ask for earlier history, from the first (newest) read. */
  older: string | null;
  /** Earlier pages were loaded by hand: the list is no longer trimmed from the front. */
  extended?: boolean;
  /** Earlier pages loaded in front, newest-loaded last: their size and the cursor they were read with. */
  pages?: { len: number; before: string }[];
  note: string | null;
  /** A message that failed delivery after it was accepted; kept until the next send. */
  delivery: string | null;
  /** The question the agent's terminal waits on, when it has one. */
  question: ChatQuestionDto | null;
}

/** An empty chat, before the first page arrives. */
export function empty(space: string = COORDINATOR): Chat {
  return { space, program: null, session: null, messages: [], cursor: "", more: false, older: null, note: null, delivery: null, question: null };
}

/**
 * Folds one answer into the chat already held.
 *
 * A page is what came after the cursor, so it is appended; a new session (the
 * agent restarted) starts the list over rather than gluing two conversations
 * together; the list is trimmed from the front to [`KEEP`].
 */
export function fold(chat: Chat | null, answer: ChatDto): Chat {
  const held = chat ?? empty(answer.space);
  const restarted = held.session !== null && answer.session !== null && held.session !== answer.session;
  const messages = restarted ? [] : held.messages.slice();
  for (const message of answer.messages) {
    messages.push(normalize(message));
  }
  return {
    space: answer.space,
    program: answer.program ?? held.program,
    session: answer.session ?? held.session,
    messages: messages.length > KEEP && !held.extended ? messages.slice(messages.length - KEEP) : messages,
    cursor: answer.cursor,
    more: answer.more,
    extended: restarted ? false : held.extended,
    older: held.session === null || restarted || held.cursor === "" ? answer.older : held.older,
    note: answer.note,
    delivery: restarted ? (answer.failure ?? null) : (answer.failure ?? held.delivery),
    question: answer.question ?? null,
  };
}

/**
 * Folds an earlier page (read with `before`) in front of the messages held.
 * The cursor stays where forward reads left it; `older` moves back to the
 * page's own cursor (null at the start of the record). A page of another
 * session is dropped.
 */
export function prepend(chat: Chat, answer: ChatDto): Chat {
  if (chat.session !== null && answer.session !== null && chat.session !== answer.session) {
    return chat;
  }
  return {
    ...chat,
    messages: answer.messages.map(normalize).concat(chat.messages),
    older: answer.older,
    extended: true,
    pages: [...(chat.pages ?? []), { len: answer.messages.length, before: chat.older ?? "" }],
  };
}

/**
 * Drops the earlier pages loaded in front, back to the newest messages, and
 * points `older` at the page before them again: what is held is capped once the
 * person is back at the bottom.
 */
export function settle(chat: Chat): Chat {
  const pages = chat.pages ?? [];
  if (pages.length === 0) {
    return chat;
  }
  const dropped = pages.reduce((sum, page) => sum + page.len, 0);
  const first = pages[0];
  return { ...chat, messages: chat.messages.slice(dropped), older: first ? first.before : chat.older, extended: false, pages: [] };
}

/** How many rows the chat draws at first, and how many each step adds. */
export const WINDOW = 60;
/** How many rows a scroll step adds (the desktop window's step). */
export const WINDOW_STEP = 40;
/** The most rows drawn at once; growing further drops rows at the other end. */
export const WINDOW_MAX = 180;

/** The slice of the timeline drawn: `size` rows, with `below` newer rows left out under them. */
export interface Win {
  size: number;
  below: number;
}

/** The window of a chat that was just opened: the newest rows. */
export function newestWindow(): Win {
  return { size: WINDOW, below: 0 };
}

/** Where `win` falls in `count` rows: the half-open range drawn. */
export function windowRange(win: Win, count: number): { start: number; end: number } {
  const end = Math.max(0, count - Math.min(win.below, Math.max(0, count - 1)));
  return { start: Math.max(0, end - win.size), end };
}

/** Grows the window upward by a step; past [`WINDOW_MAX`] the newest rows drop off. */
export function growUp(win: Win, count: number): Win {
  const { start } = windowRange(win, count);
  if (start <= 0) {
    return win;
  }
  const size = win.size + WINDOW_STEP;
  return size > WINDOW_MAX ? { size: WINDOW_MAX, below: win.below + (size - WINDOW_MAX) } : { size, below: win.below };
}

/**
 * An earlier page of `added` rows landed above a window that began at the oldest
 * row: take them into the window (past [`WINDOW_MAX`] the newest rows drop off),
 * so they are drawn and the reader can go on up.
 */
export function afterPrepend(win: Win, added: number): Win {
  if (added <= 0) {
    return win;
  }
  const size = win.size + added;
  return size > WINDOW_MAX ? { size: WINDOW_MAX, below: win.below + (size - WINDOW_MAX) } : { size, below: win.below };
}

/** `added` newer rows arrived while the reader is up in history: the drawn slice stays where it was. */
export function afterAppend(win: Win, added: number): Win {
  return win.below > 0 && added > 0 ? { size: win.size, below: win.below + added } : win;
}

/** Grows the window downward by a step; back at the newest rows it shrinks to [`WINDOW`]. */
export function growDown(win: Win): Win {
  if (win.below <= 0) {
    return win.size > WINDOW ? newestWindow() : win;
  }
  const below = Math.max(0, win.below - WINDOW_STEP);
  return below === 0 ? newestWindow() : { size: win.size, below };
}

/**
 * The reader sits at the bottom of the drawn slice (`fromBottom` px from its
 * end) with newer rows left out: no further scroll event will come, so go
 * straight to the newest rows. Otherwise a step down, as [`growDown`].
 */
export function scrollDown(win: Win, fromBottom: number): Win {
  return win.below > 0 && fromBottom < 48 ? newestWindow() : growDown(win);
}

/** One message with the fields a row draws always present. */
export function normalize(message: ChatMessageDto): ChatMessageDto {
  return {
    role: message.role === "assistant" || message.role === "news" ? message.role : "user",
    text: String(message.text ?? ""),
    tools: Array.isArray(message.tools)
      ? message.tools.map((tool) => ({ name: String(tool.name ?? "tool"), summary: String(tool.summary ?? "") }))
      : [],
    at_ms: Number.isFinite(message.at_ms) ? message.at_ms : null,
    attachments: Array.isArray(message.attachments) ? message.attachments.filter((path) => typeof path === "string" && path !== "") : [],
  };
}

/**
 * The name a file chip shows for an attached file's path: the file's own name,
 * minus the `N-` the service puts before it when it copies the file into the
 * message's folder.
 */
export function attachmentName(path: string): string {
  const base = path.split(/[\\/]/).filter(Boolean).pop() ?? path;
  return base.replace(/^\d+-/, "");
}

/** Whether a message came from the person, which decides its side. */
export function mine(message: ChatMessageDto): boolean {
  return message.role === "user";
}

/** One tool call as a row states it: `Bash · shprd tick --once`. */
export function toolLine(tool: { name: string; summary: string }): string {
  const summary = tool.summary.trim();
  return summary === "" ? tool.name : `${tool.name} · ${summary}`;
}

/** The time a message's row shows, or `""` when the program recorded none. */
export function when(atMs: number | null | undefined): string {
  if (atMs === null || atMs === undefined || !Number.isFinite(atMs) || atMs <= 0) {
    return "";
  }
  const at = new Date(atMs);
  const hours = String(at.getHours()).padStart(2, "0");
  const minutes = String(at.getMinutes()).padStart(2, "0");
  return `${hours}:${minutes}`;
}

/** The words an empty chat shows, by the space it is for. */
export function emptyWords(space: string): string {
  return space === COORDINATOR ? WORDS.emptyCoordinator : WORDS.emptyTask;
}

/** The body `POST /api/chat` takes, or `null` when nothing worth sending was typed. */
export function outgoing(space: string, text: string): ChatSendDto | null {
  const words = text.trim();
  return words === "" ? null : { space: space || COORDINATOR, text: words };
}

/** How many characters of a quoted message the quote keeps. */
export const QUOTE_MAX = 200;

/** A message being replied to: who wrote it, a short excerpt, and which row it is. */
export interface Quote {
  author: string;
  excerpt: string;
  /** The row's key, so a click on the strip can scroll to the original. */
  key: string;
}

/**
 * A message as plain words: code fences, headings, list and quote markers,
 * bold/italic/code marks, link syntax and table pipes (and a table's rule row)
 * removed, and every line break turned into a space, so
 * `**Changed now:**\n- **Review rounds**` reads `Changed now: Review rounds`.
 */
export function plainText(text: string): string {
  return text
    .split("\n")
    .filter((line) => !/^\s{0,3}([-*_])(\s*\1){2,}\s*$/.test(line))
    .filter((line) => !(line.includes("|") && /^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?\s*$/.test(line)))
    .map((line) =>
      line
        .replace(/^\s*(```|~~~).*$/, "")
        .replace(/^\s{0,3}#{1,6}\s+/, "")
        .replace(/^\s*>+\s?/, "")
        .replace(/^\s*([-*+]|\d+[.)])\s+/, "")
        .replace(/^\s*\|/, "")
        .replace(/\|\s*$/, "")
        .replace(/\s*\|\s*/g, " "),
    )
    .join(" ")
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/(?<![\w*])\*\*(?=\S)(.+?)(?<=\S)\*\*(?!\w)/g, "$1")
    .replace(/(?<![\w])__(?=\S)(.+?)(?<=\S)__(?!\w)/g, "$1")
    .replace(/(?<![\w*])\*(?=[\w(\[])(.+?)(?<=\S)\*(?!\w)/g, "$1")
    .replace(/(?<!\w)_(?=\S)(.+?)(?<=\S)_(?!\w)/g, "$1")
    .replace(/~~(.+?)~~/g, "$1")
    .replace(/`+([^`]*)`+/g, "$1")
    .replace(/[*`]{2,}/g, "")
    .replace(/(^|\s)_{2,}(?=\s|$)/g, "$1")
    .replace(/(^|\s)[-*+]\s+(?=\S)/g, "$1")
    .replace(/\s+/g, " ")
    .trim();
}

/** The short plain-text excerpt a quote carries: markdown removed, one line, cut at [`QUOTE_MAX`]. */
export function excerptOf(text: string): string {
  const flat = plainText(text);
  return flat.length > QUOTE_MAX ? `${flat.slice(0, QUOTE_MAX - 1).trimEnd()}…` : flat;
}

/**
 * The text a reply is sent as: the quoted message as a `> Author: excerpt`
 * block, a blank line, then the person's words. The agent reads that block as
 * the message being answered; the sent bubble takes it back out ([`splitQuote`]).
 */
export function withQuote(quote: Quote | null, words: string): string {
  return quote === null ? words : `> ${quote.author}: ${quote.excerpt}\n\n${words}`;
}

/** A sent message taken apart: the quote it opens with (when it has one) and the person's own words. */
export function splitQuote(text: string): { quote: { author: string; excerpt: string } | null; body: string } {
  const lines = text.split("\n");
  let n = 0;
  while (n < lines.length && (lines[n] ?? "").startsWith(">")) {
    n += 1;
  }
  // A quote block is closed by a blank line (or is the whole message).
  if (n === 0 || (n < lines.length && (lines[n] ?? "").trim() !== "")) {
    return { quote: null, body: text };
  }
  const quoted = lines.slice(0, n).map((line) => line.replace(/^>\s?/, "")).join(" ").trim();
  const body = lines.slice(n).join("\n").trim();
  const found = /^([^:\n]{1,40}): (.*)$/s.exec(quoted);
  return { quote: found ? { author: found[1] ?? "", excerpt: plainText(found[2] ?? "") } : { author: "", excerpt: plainText(quoted) }, body };
}

/** A stable key for a message, for its fold state and its row. */
export function messageKey(message: ChatMessageDto): string {
  const tools = message.tools.map((tool) => `${tool.name}=${tool.summary}`).join("|");
  return `m:${message.at_ms ?? "-"}:${message.role}:${message.text.slice(0, 24)}:${tools.slice(0, 48)}`;
}

/** About how many lines `text` takes: each line wraps at `width`. */
export function lineCount(text: string, width = LINE_CHARS): number {
  return text
    .split("\n")
    .reduce((sum, line) => sum + Math.max(1, Math.ceil(line.length / Math.max(8, width))), 0);
}

/** What a bubble draws: the whole reply, or its first lines and a "Show more". */
export function folding(text: string, open = false, width = LINE_CHARS): { text: string; foldable: boolean; folded: boolean } {
  const total = lineCount(text, width);
  if (open || total <= FOLD_TALL) {
    return { text, foldable: total > FOLD_TALL, folded: false };
  }
  const out: string[] = [];
  let room = FOLD;
  for (const line of text.split("\n")) {
    if (room <= 0) {
      break;
    }
    const n = Math.max(1, Math.ceil(line.length / Math.max(8, width)));
    out.push(n > room ? line.slice(0, room * width) : line);
    room -= n;
  }
  return { text: out.join("\n"), foldable: true, folded: true };
}

/** One row of the timeline. */
export type Row =
  | { kind: "top"; key: string }
  | { kind: "message"; key: string; message: ChatMessageDto }
  | { kind: "card"; key: string; card: Card };

/**
 * The messages in the order they happened: each timestamped message sits by its time, so a message the
 * person sent while the agent was mid-turn (Claude Code records it after the reply it interrupted, stamped
 * with the send time) shows between the steps written before and after it. A message with no time stays right
 * after the message before it; equal times keep the record's order, so the order is stable as a turn streams in. Nothing
 * is added or dropped.
 */
export function inTimeOrder(messages: ChatMessageDto[]): ChatMessageDto[] {
  let last = -Infinity;
  return messages
    .map((message, at) => {
      if (typeof message.at_ms === "number") {
        last = message.at_ms;
      }
      return { message, at, time: last };
    })
    .sort((a, b) => a.time - b.time || a.at - b.at)
    .map((entry) => entry.message);
}

/**
 * The timeline: the messages with the cards that wait for an answer among them.
 * A card with a time sits before the first message written after it; the rest end
 * the timeline, where the newest thing is.
 */
export function timeline(chat: Chat | null, cards: Card[] = []): Row[] {
  const rows: Row[] = [];
  const messages = inTimeOrder(chat?.messages ?? []);
  const waiting = cards.slice().sort((a, b) => (a.at ?? Infinity) - (b.at ?? Infinity));
  let next = 0;
  const used = new Map<string, number>();
  // "Start of conversation" is only true when nothing earlier exists: with
  // `more` pages to come or an `older` cursor, the top of the list is not the start.
  if (!chat?.more && !chat?.older && messages.length > 0) {
    rows.push({ kind: "top", key: "top" });
  }
  for (const message of messages) {
    for (;;) {
      const card = waiting[next];
      if (card === undefined || card.at === null || message.at_ms === null || card.at >= message.at_ms) {
        break;
      }
      rows.push({ kind: "card", key: card.id, card });
      next += 1;
    }
    // Two messages can share every field the key reads: the repeat gets a suffix.
    const base = messageKey(message);
    const seen = used.get(base) ?? 0;
    used.set(base, seen + 1);
    rows.push({ kind: "message", key: seen === 0 ? base : `${base}#${seen}`, message });
  }
  for (; next < waiting.length; next += 1) {
    const card = waiting[next];
    if (card !== undefined) {
      rows.push({ kind: "card", key: card.id, card });
    }
  }
  return rows;
}

/**
 * What a drawn window that does not fill its scroller needs: with no overflow
 * there is nothing to scroll, so no scroll event will ever ask for more. Grow
 * the window while rows are held above it, then fetch the page before the
 * oldest held message, until the content overflows or the start is reached.
 */
export function fillStep(win: Win, count: number, older: string | null, view: { scrollHeight: number; clientHeight: number }): "grow" | "fetch" | null {
  if (view.clientHeight <= 0 || view.scrollHeight > view.clientHeight) {
    return null;
  }
  if (windowRange(win, count).start > 0) {
    return "grow";
  }
  return older !== null && older !== "" ? "fetch" : null;
}
