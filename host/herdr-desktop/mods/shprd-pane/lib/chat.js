// Reading a chat: the one place a mod turns `GET /api/chat` into the rows a panel
// draws.
//
// The service reads the agent's own record and hands back a page and a cursor
// (`crates/shprd-server/src/chat.rs`, `crates/shprd-agents/src/transcript.rs`),
// so a mod never parses a transcript and never decides what a message is: it
// folds the pages together and draws them. The panel is the coordinator's, and
// M10.5's task thread reads the same pages through the same functions.
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `mods/chat/main.js` (the bubble list, the "show more" folding, the
//   composer and its pending line), `core/chat-reader.js` (`KEEP`, the page of
//   messages a window holds)
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik
//
// Shared: the source is `mods/lib/chat.js`; `bin/sync-shared` copies it into
// every mod folder as `lib/chat.js`. Edit the source, never a copy.

import { cut } from "./board.js";
import { spaceIndex } from "./spaces.js";

/** How many messages a panel keeps, as Shepherdr's reader keeps `KEEP = 2000`
 * records and its chat draws 200-record pages. */
export const KEEP = 1000;

/** How many characters one bubble shows before it is folded. */
export const BUBBLE_MAX = 420;

/**
 * How much of a bubble the sidebar's short panel shows.
 *
 * The coordinator's panel is 190 px tall and the side panel's thread is where a
 * long answer is read in full, so a short panel folds a message instead of
 * hiding its end past an edge nobody can scroll to.
 */
export const COMPACT_MAX = 110;

/**
 * Shepherdr's column width, which now only sizes a message bubble: rows fill the
 * pane, [`GUTTER`] px in from each edge (SHPR-80). The shprd layout's centre pane
 * is wider than Shepherdr's (about 1060 pt against 865 in a 1919 pt window), so a
 * capped, centred column left about 120 px of margin each side where Shepherdr
 * leaves 36; filling the pane gives the same 36 at any width.
 */
export const COLUMN = 760;
/** The room a row keeps at each side of the pane: Shepherdr's measured 36 px from the edge to a message. */
export const GUTTER = 36;
/** The widest a message bubble is at a pane width: 80% of the column or the pane. */
export function bubbleWidth(width) {
  return Math.max(240, Math.floor(Math.min(Number(width) || 0, COLUMN) * 0.8));
}

/** About how wide one character of 13 px body text is, in px (the person's bubbles). */
export const BUBBLE_CHAR = 7;
/** The person's bubble side padding (12 + 12) and border (1 + 1), in px. */
export const BUBBLE_PAD = 26;

/**
 * The width a message's bubble is given: its longest line at about 8 px a
 * character plus the bubble's padding, never past [`bubbleWidth`] and never
 * under 120. A bubble sized by its content alone collapsed to one letter per
 * row when its text was shorter than the column (SHPR-79 e2e run: "T1 landed.
 * T2 and T3 can now start" drawn as a strip), because the markdown view
 * measures a shrink-wrapped parent at its narrowest; a definite width cannot.
 *
 * With `mine` set (the person's own bubble) it hugs the text tighter, at
 * [`BUBBLE_CHAR`] px a character plus [`BUBBLE_PAD`], so a short message of
 * theirs leaves no wide empty gap. The coordinator's bubbles keep the roomier
 * 8 px / 30 / 120 sizing above.
 */
export function bubbleSpan(text, paneWidth, mine = false) {
  const longest = String(text ?? "")
    .split("\n")
    .reduce((most, line) => Math.max(most, line.length), 0);
  const [char, pad, least] = mine ? [BUBBLE_CHAR, BUBBLE_PAD, 96] : [8, 30, 120];
  return Math.min(bubbleWidth(paneWidth), Math.max(least, Math.ceil(longest * char + pad)));
}

/**
 * The shared key the chat writes while it shows a dialog's cards: `{ [space]: at }`.
 * The pane header's *Needs you* mark reads it, so the mark is there exactly
 * while the cards are, and goes when they do (answered in the chat or in the
 * terminal).
 */
export const ASKING_KEY = "shprd.chat.asking";

/** How long a flag stays believed without the chat writing it again, ms. */
export const ASKING_FRESH_MS = 15_000;

/** The flags with `space` set (cards shown) or cleared, and stale ones dropped. */
export function withAsking(flags, space, on, now = Date.now()) {
  const next = {};
  for (const [key, at] of Object.entries(flags ?? {})) {
    if (key !== space && now - at < ASKING_FRESH_MS) next[key] = at;
  }
  if (on) next[space] = now;
  return next;
}

/** Whether `space`'s chat is showing a dialog's cards right now. */
export function isAsking(flags, space, now = Date.now()) {
  const at = (flags ?? {})[space ?? COORDINATOR];
  return Number.isFinite(at) && now - at < ASKING_FRESH_MS;
}

/** The space a panel shows when it was not told: the coordinator's. */
export const COORDINATOR = "coordinator";

/** An empty chat, before the first page arrives. */
export function empty(space = COORDINATOR) {
  return {
    space,
    program: null,
    session: null,
    messages: [],
    cursor: "",
    more: false,
    older: null,
    expanded: false,
    note: null,
    /** The question the agent's terminal waits on, as the service reads it from the record. */
    question: null,
  };
}

/**
 * Fold one answer into the chat the panel already holds.
 *
 * A page is *what came after the cursor*, so it is appended. The one exception
 * is a new session — the agent restarted, or the space was handed to another
 * program — where the panel starts over rather than gluing two conversations
 * together (unless `keep` names why the person restarted it: then the old
 * messages stay, followed by one news line saying `keep`). The list is trimmed from the front to [`KEEP`], because a panel
 * that grew for ever would cost a render its time budget.
 */
export function fold(chat, answer, keep = null) {
  const held = chat ?? empty(answer?.space ?? COORDINATOR);
  // A panel whose newest messages were dropped to stay within `KEEP` while the
  // person is far back (see `foldOlder`) takes no forward page: the view must not
  // move under them. Back at the bottom, `settle` clears this and the next read
  // is the newest page again.
  if (held.detached === true && (answer?.session ?? null) === held.session) {
    return { ...held, more: Boolean(answer?.more), note: answer?.note ?? null, question: answer?.question ?? null };
  }
  const session = answer?.session ?? null;
  const restarted = held.session !== null && session !== null && held.session !== session;
  // A restart the person asked for (the model picker) keeps what was said so far
  // and says why the conversation changed hands, instead of an empty panel.
  // A panel that trimmed its front asked for a fresh first read (its cursor is
  // empty): that read is the newest page again, with a new `older` cursor, so
  // it replaces what is held instead of following it.
  const resync = !restarted && held.session !== null && held.cursor === "";
  const messages = (restarted && keep === null) || resync ? [] : held.messages.slice();
  if (restarted && keep !== null) {
    messages.push(normalize({ role: "news", text: String(keep), tools: [], at_ms: Date.now() }));
  }
  for (const message of answer?.messages ?? []) messages.push(normalize(message));
  // Trimming the front leaves a gap between it and the `older` cursor, so a
  // panel whose person went back through history keeps what it loaded.
  const first = restarted || held.session === null || held.cursor === "";
  const expanded = !restarted && held.expanded === true;
  const trims = !expanded && messages.length > KEEP;
  const kept = trims ? messages.slice(messages.length - KEEP) : messages;
  return {
    space: answer?.space ?? held.space,
    program: answer?.program ?? held.program,
    session: session ?? held.session,
    messages: kept,
    // Trimmed: start over from the newest page on the next read, so earlier
    // history stays reachable through a fresh `older` cursor.
    cursor: trims ? "" : (answer?.cursor ?? held.cursor),
    more: Boolean(answer?.more),
    // The first read names where history goes back from; later pages follow
    // forward and leave it alone.
    older: first ? (answer?.older ?? null) : (held.older ?? null),
    expanded,
    note: answer?.note ?? null,
    // Every page says whether a question waits now: it is the record's end, not a message.
    question: answer?.question ?? null,
  };
}

/**
 * Fold an *older* page (the answer to `before=`) in front of the messages held.
 *
 * The forward cursor stays as it is. A page for another session is dropped.
 */
export function foldOlder(chat, answer) {
  if (!chat || (answer?.session ?? null) !== chat.session) return chat;
  const before = (answer?.messages ?? []).map(normalize);
  const all = [...before, ...chat.messages];
  // Held messages stay within `KEEP` however far back the person reads: past it
  // the *newest* are dropped (the person is at the oldest end), the forward
  // cursor starts over (`""`) and `detached` keeps forward pages from moving
  // the view until `settle` brings the newest page back.
  const over = all.length > KEEP;
  return {
    ...chat,
    messages: over ? all.slice(0, KEEP) : all,
    cursor: over ? "" : chat.cursor,
    detached: over || chat.detached === true,
    older: answer?.older ?? null,
    expanded: true,
  };
}

/** How many of the newest messages a chat draws on open and back at the bottom. */
export const WINDOW = 60;
/** How many more messages the drawn window takes when the person scrolls near its top. */
export const WINDOW_STEP = 40;
/** Pixels from the top of the scroll area that count as "near the top". */
export const NEAR_TOP = 160;
/** Pixels from the end of the content that count as "at the bottom". */
export const NEAR_BOTTOM = 24;

/** The window after the person scrolled near its top: `step` more, never beyond what is held. */
export function growWindow(win, held, step = WINDOW_STEP) {
  return Math.min(Math.max(held, 0), Math.max(win, 0) + step);
}

/** The window back at the bottom: the newest rows again (or all there are). */
export function shrinkWindow(held, win = WINDOW) {
  return Math.min(Math.max(held, 0), win);
}

/**
 * The window keeping its top message where it is when messages come in at the
 * newest end (or older pages in front): the count from the end that starts at
 * `top`. When `top` is no longer held (a resync replaced it) the window starts over.
 */
export function anchorWindow(messages, top, win = WINDOW) {
  const at = top ? messages.indexOf(top) : -1;
  return at >= 0 ? messages.length - at : shrinkWindow(messages.length, win);
}

/**
 * The chat as drawn through a window of its newest `win` messages. A window that
 * does not reach the oldest message held has no "older" or "start" row: its top
 * is not where history ends.
 */
export function windowed(chat, win) {
  const messages = chat?.messages ?? [];
  if (win >= messages.length) return chat;
  return { ...chat, messages: messages.slice(messages.length - win), older: null, more: true };
}

/** Whether the scroll area shows the end of its content (or has nothing to scroll). */
export function atBottom({ y = 0, view = 0, content = 0 } = {}) {
  return content <= view + NEAR_BOTTOM || y + view >= content - NEAR_BOTTOM;
}

/**
 * The chat back at the bottom. A chat that dropped its newest messages
 * (`detached`) or holds more than `KEEP` asks for a fresh first read (cursor
 * `""`): the next read is the newest page again, with a fresh `older` cursor.
 * Otherwise it is unchanged.
 */
export function settle(chat) {
  if (!chat) return chat;
  if (chat.detached !== true && chat.messages.length <= KEEP) return chat;
  const messages = chat.detached === true ? chat.messages : chat.messages.slice(chat.messages.length - KEEP);
  return { ...chat, messages, cursor: "", detached: false, expanded: false };
}

/** One message of an answer, with the fields a row draws always present. */
export function normalize(message) {
  return {
    role: message?.role === "assistant" || message?.role === "news" ? message.role : "user",
    text: String(message?.text ?? ""),
    tools: Array.isArray(message?.tools)
      ? message.tools.map((tool) => ({
          name: String(tool?.name ?? "tool"),
          summary: String(tool?.summary ?? ""),
        }))
      : [],
    at_ms: Number.isFinite(message?.at_ms) ? message.at_ms : null,
    attachments: attachmentsOf(message?.attachments),
  };
}

/**
 * A message's attached files as chips: `{ path, name }`. The service sends
 * paths; the name is the file's own, minus the `N-` the service puts before it
 * when it copies the file into the message's folder. A chip already shaped
 * `{ path, name }` (an echo's) is kept.
 */
export function attachmentsOf(list) {
  if (!Array.isArray(list)) return [];
  return list
    .map((item) => {
      const path = typeof item === "string" ? item : String(item?.path ?? "");
      if (path === "") return null;
      const given = typeof item === "string" ? "" : String(item?.name ?? "");
      const base = path.split("/").filter(Boolean).pop() ?? path;
      return { path, name: given !== "" ? given : base.replace(/^\d+-/, "") };
    })
    .filter((chip) => chip !== null);
}

/** The last `count` messages, oldest first: what a short panel can draw. */
export function latest(chat, count) {
  const messages = chat?.messages ?? [];
  return messages.slice(Math.max(0, messages.length - count));
}

/** Whether a message came from the person, which is what decides its side. */
export function mine(message) {
  return message?.role === "user";
}

/** One tool call as a row states it: `Bash · shprd tick --once`. */
export function toolLine(tool) {
  const name = String(tool?.name ?? "tool");
  const summary = String(tool?.summary ?? "").trim();
  return summary === "" ? name : `${name} · ${summary}`;
}

/** What a tool call did, in Shepherdr's words: read, edit, run, search, web, agent, plan or tool. */
export function toolKind(name) {
  const n = String(name ?? "").toLowerCase();
  if (/^(read|view|cat|notebookread)$/.test(n)) return "read";
  if (/^(edit|write|multiedit|notebookedit|apply_patch|patch|str_replace.*)$/.test(n)) return "edit";
  if (/^(bash|shell|exec|exec_command|run|command|bashoutput|local_shell)$/.test(n)) return "run";
  if (/^(grep|glob|ls|find|search|toolsearch)$/.test(n)) return "search";
  if (/^(webfetch|websearch|fetch)$/.test(n)) return "web";
  if (/^(task|agent|subagent)$/.test(n)) return "agent";
  if (/^(todowrite|update_plan|plan|exitplanmode)$/.test(n)) return "plan";
  return "tool";
}

/**
 * A run of tool calls as one folded line (Shepherdr `core/chat-log.js`
 * `summary`): "Ran a command", "Read a file, ran 2 commands".
 */
export function toolsSummary(calls) {
  const n = {};
  for (const call of calls ?? []) {
    const kind = toolKind(call?.name);
    n[kind] = (n[kind] ?? 0) + 1;
  }
  const say = (k, one, many) => (n[k] ? (n[k] === 1 ? one : many.replace("#", n[k])) : null);
  const parts = [
    say("read", "read a file", "read # files"),
    say("edit", "edited a file", "edited # files"),
    say("run", "ran a command", "ran # commands"),
    say("search", "searched", "searched # times"),
    say("web", "looked on the web", "looked on the web # times"),
    say("agent", "asked a helper", "asked # helpers"),
    say("plan", "updated its plan", "updated its plan"),
    say("tool", "used a tool", "used # tools"),
  ].filter(Boolean);
  const line = parts.join(", ");
  return line ? line[0].toUpperCase() + line.slice(1) : "Worked";
}

/**
 * The name a pane's header gives an agent of shprd's own: "shprd · claude",
 * the way Shepherdr labels its Assistant ("Assistant · claude"). The program's
 * own name ("Claude Code") is its first word, lowercased.
 */
export function agentLabel(programName) {
  const word = String(programName ?? "").trim().split(/\s+/)[0].toLowerCase();
  return word === "" ? "shprd" : `shprd · ${word}`;
}

/** How much of a bubble is drawn: the words up to [`BUBBLE_MAX`]. */
export function bubble(text, max = BUBBLE_MAX) {
  const words = String(text ?? "").trim();
  if (words === "") return "";
  if (words.length <= max) return words;
  return `${words.slice(0, max - 1)}…`;
}

/**
 * What a chat with nothing to draw says, in the panel and not in a tooltip.
 *
 * The service's own `note` wins when it sent one ("claude has not written a
 * session for /work/repo yet"), because it knows which program and directory it
 * looked at. A page that came back empty without a note is a conversation with
 * nothing new in it, which is not a failure and should not read as one. A look
 * that finds nothing new while the panel already shows the conversation says
 * nothing at all: a permanent "nothing new" under the messages is noise, not
 * news.
 */
export function status(chat) {
  if ((chat?.messages ?? []).length > 0) return null;
  return chat?.note || "Nothing yet.";
}

/** How many characters of a quoted message the quote keeps. */
export const QUOTE_MAX = 200;

/**
 * A message as plain words: code fences, headings, list and quote markers,
 * bold/italic/code marks, link syntax and table pipes (and the table's rule
 * row) removed, and every line break turned into a space, so
 * `**Changed now:**\n- **Review rounds**` reads `Changed now: Review rounds`.
 */
export function plainText(text) {
  return String(text ?? "")
    .split("\n")
    .filter((line) => !/^\s{0,3}([-*_])(\s*\1){2,}\s*$/.test(line))
    .filter((line) => !/^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?\s*$/.test(line) || !line.includes("|"))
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
export function excerptOf(text) {
  const flat = plainText(text);
  return flat.length > QUOTE_MAX ? `${flat.slice(0, QUOTE_MAX - 1).trimEnd()}…` : flat;
}

/**
 * `text` wrapped at `perLine` characters (on word breaks) into at most
 * `maxLines` whole lines. When more is left, the last line is shortened to
 * leave room for an ellipsis, so a quote is never cut through the middle of a line.
 */
export function clipLines(text, perLine, maxLines = 2) {
  const width = Number.isFinite(perLine) ? Math.max(4, Math.floor(perLine)) : 40;
  const words = String(text ?? "").split(/\s+/).filter(Boolean);
  const lines = [];
  let line = "";
  let at = 0;
  for (; at < words.length; at += 1) {
    let word = words[at];
    if (word.length > width) {
      // A word longer than a line is split at the line width.
      if (line !== "") {
        lines.push(line);
        line = "";
        if (lines.length === maxLines) break;
      }
      words.splice(at + 1, 0, word.slice(width));
      word = word.slice(0, width);
    }
    const next = line === "" ? word : `${line} ${word}`;
    if (next.length <= width) {
      line = next;
      continue;
    }
    lines.push(line);
    line = word;
    if (lines.length === maxLines) break;
  }
  if (lines.length < maxLines) {
    if (line !== "") lines.push(line);
    return lines;
  }
  // The last allowed line is full and more words follow: end it with an ellipsis.
  let last = lines[maxLines - 1];
  while (last.length + 1 > width && last.includes(" ")) last = last.slice(0, last.lastIndexOf(" "));
  if (last.length + 1 > width) last = last.slice(0, width - 1);
  lines[maxLines - 1] = `${last.replace(/[\s.,;:]+$/, "")}…`;
  return lines;
}

/** The height in px of a quote's accent bar: one 16 px row for the author (when shown) and one per text line. */
export function quoteHeight(author, lines) {
  return 16 * ((author ? 1 : 0) + lines);
}

/**
 * The text a reply is sent as: the quoted message as a `> Author: excerpt`
 * block, a blank line, then the person's words. The agent reads the block as the
 * message being answered; the sent bubble takes it back out ([`splitQuote`]).
 * `quote` is `{ author, excerpt }` or null.
 */
export function withQuote(quote, words) {
  const line = quote ? `> ${quote.author}: ${quote.excerpt}` : "";
  return quote ? `${line}\n\n${words}`.trimEnd() : words;
}

/** A sent message taken apart: `{ quote: { author, excerpt } | null, body }`. */
export function splitQuote(text) {
  const whole = String(text ?? "");
  const lines = whole.split("\n");
  let n = 0;
  while (n < lines.length && (lines[n] ?? "").startsWith(">")) n += 1;
  // A quote block is closed by a blank line (or is the whole message).
  if (n === 0 || (n < lines.length && (lines[n] ?? "").trim() !== "")) return { quote: null, body: whole };
  const quoted = lines.slice(0, n).map((line) => line.replace(/^>\s?/, "")).join(" ").trim();
  const body = lines.slice(n).join("\n").trim();
  const found = /^([^:\n]{1,40}): ([\s\S]*)$/.exec(quoted);
  return { quote: found ? { author: found[1], excerpt: plainText(found[2]) } : { author: "", excerpt: plainText(quoted) }, body };
}

/**
 * The body `POST /api/chat` takes, or `null` when the person has typed nothing
 * worth sending.
 *
 * The words are trimmed and never sent empty: an empty turn is a submit of a
 * key that was pressed twice, not a message. A `quote` (the message being
 * replied to) goes before the words as a `> ` block; it is never a message alone.
 */
export function outgoing(space, text, files = [], quote = null) {
  const words = String(text ?? "").trim();
  const attached = (files ?? []).filter((file) => (typeof file?.path === "string" && file.path !== "") || (typeof file?.upload === "string" && file.upload !== ""));
  // Files alone are a message: the service names them to the agent.
  if (words === "" && attached.length === 0) return null;
  const body = { space: space || COORDINATOR, text: withQuote(quote, words) };
  if (attached.length > 0) body.attachments = attached.map((file) => (file.upload ? { upload: file.upload, name: file.name } : { path: file.path, name: file.name }));
  return body;
}

/** How long an echo that the transcript has not confirmed yet stays on screen. */
export const ECHO_TTL_MS = 2 * 60 * 1000;

/**
 * The line a message shows the instant it is sent (the optimistic echo): the
 * person's words, with each attached file named, as the agent's own record will
 * say them once it has read the turn.
 */
export function echoOf(body, now = Date.now()) {
  const files = (body?.attachments ?? []).map((file) => String(file?.name ?? file?.path ?? "")).filter((name) => name !== "");
  const text = String(body?.text ?? "");
  const chips = attachmentsOf((body?.attachments ?? []).map((file) => ({ path: String(file?.path ?? ""), name: String(file?.name ?? "") })));
  return { text, files, chips, shown: text, at_ms: now, sent: false };
}

/** Words with every run of whitespace one space: the transcript may fold a blank line the composer sent. */
function squash(text) {
  return String(text ?? "").replace(/\s+/g, " ").trim();
}

/** How far before the send a transcript line may be stamped and still be its turn (clock slack). */
const ECHO_SKEW_MS = 5000;

/**
 * Whether a transcript message is the turn an echo stands for: the same words
 * (the reader has already taken the attachment note, Claude's `[Image #N]` and
 * `[Image: source: …]` out of a line, so what is left is what the person wrote),
 * recorded no earlier than the send, with as many files as the echo has when the
 * line names any. A line a read brought in from before the send is never this
 * turn, and a longer line that merely starts with the words is not either.
 */
export function confirms(echo, message) {
  if (message?.role !== "user") return false;
  if (typeof message.at_ms === "number" && message.at_ms < echo.at_ms - ECHO_SKEW_MS) return false;
  if (squash(message?.text) !== squash(echo.text)) return false;
  const held = message.attachments ?? [];
  // A line with no files yet is a Claude line whose `[Image: source]` line has not been read: still this turn.
  if (echo.files.length === 0) return held.length === 0;
  if (held.length === 0) return true;
  if (held.length !== echo.files.length) return false;
  // The stored copy's name is not the name the person saw (the service tidies it, a pasted screenshot is
  // stored under its own capture time), so the files are matched by how many there are, never by name.
  return true;
}

/**
 * The transcript's messages with the files of each sent turn named as the person saw them: a message that
 * an echo stands for (one echo per message) keeps the echo's file names, never the stored copy's (the service
 * tidies a name, a pasted screenshot is stored under its capture time). Paths stay the stored ones.
 */
export function nameSent(echoes, messages) {
  const left = (echoes ?? []).slice();
  return (messages ?? []).map((message) => {
    const at = left.findIndex((echo) => confirms(echo, message));
    if (at === -1) return message;
    const [echo] = left.splice(at, 1);
    const held = message.attachments ?? [];
    const sent = echo.chips ?? [];
    if (held.length === 0 || held.length !== sent.length) return message;
    return { ...message, attachments: held.map((chip, i) => ({ ...chip, name: sent[i].name !== "" ? sent[i].name : chip.name })) };
  });
}

/** How long an echo waits for its own line before another line of the same turn replaces it. */
export const ECHO_GRACE_MS = 15 * 1000;

/**
 * The echoes still waiting after an answer: each transcript message that is the
 * turn of an echo removes that one echo (never two for one message), and an echo
 * the transcript never confirmed goes after [`ECHO_TTL_MS`].
 */
export function settleEchoes(echoes, messages, now = Date.now()) {
  const left = (echoes ?? []).slice();
  const unclaimed = [];
  for (const message of messages ?? []) {
    const at = left.findIndex((echo) => confirms(echo, message));
    if (at !== -1) left.splice(at, 1);
    else if (message?.role === "user") unclaimed.push(message);
  }
  // A program may rewrite the line past matching (words and all). An echo that waited its grace, with a user line of
  // its turn beside it that no echo claimed, is that line: it goes, never a second bubble.
  for (let at = left.length - 1; at >= 0; at -= 1) {
    const echo = left[at];
    if (echo.failed === true || now - echo.at_ms < ECHO_GRACE_MS) continue;
    const turn = unclaimed.findIndex((message) => typeof message.at_ms === "number" && message.at_ms >= echo.at_ms - ECHO_SKEW_MS);
    if (turn === -1) continue;
    unclaimed.splice(turn, 1);
    left.splice(at, 1);
  }
  // A failed echo is the record of a lost message: it stays until the person sends again.
  return left.filter((echo) => echo.failed === true || now - echo.at_ms < ECHO_TTL_MS);
}

/**
 * A page said the newest message of `slot` failed delivery late (`failure`):
 * that echo is marked failed (it stays, with a line saying so, and does not
 * expire) and its words are handed back for the composer.
 *
 * Returns `{ echoes, words }`; `words` is `null` when the slot has no live echo.
 */
export function failLatest(echoes, slot) {
  const list = (echoes ?? []).slice();
  for (let at = list.length - 1; at >= 0; at -= 1) {
    if (list[at].slot !== slot || list[at].failed === true) continue;
    const words = list[at].typed ?? list[at].text;
    list[at] = { ...list[at], failed: true };
    return { echoes: list, words };
  }
  return { echoes: list, words: null };
}

/** The line under a failed echo's words. */
export const NOT_DELIVERED = "⚠ not delivered";

/** The chat as drawn: what the transcript holds, then the turns it has not shown yet. */
export function withEchoes(chat, echoes) {
  if (!echoes || echoes.length === 0) return chat;
  const messages = (chat?.messages ?? []).concat(
    echoes.map((echo) =>
      normalize({
        role: "user",
        text: echo.failed === true ? `${echo.shown}\n${NOT_DELIVERED}` : echo.shown,
        tools: [],
        at_ms: echo.at_ms,
        attachments: echo.chips ?? [],
      }),
    ),
  );
  return { ...chat, messages };
}

/**
 * What a key press in the composer does: `"send"` (Enter, also with Ctrl or Cmd),
 * `"newline"` (Alt+Enter, which the text area would not turn into one itself) or
 * `null` (anything else, Shift+Enter included: the text area makes that a new
 * line). The composer asks this before the text area sees the key, because the
 * text area's own `submit` event is only Ctrl/Cmd+Enter: a plain Enter reached
 * it as a new line (SHPR-84).
 */
export function keyAction(event) {
  const key = String(event?.key ?? "").toLowerCase();
  if (key !== "enter" && key !== "return") return null;
  const m = event?.modifiers ?? {};
  if (m.alt) return "newline";
  if (m.shift) return null;
  return "send";
}

/** The time a message's row shows, or `""` when the program recorded none. */
export function when(atMs) {
  if (!Number.isFinite(atMs) || atMs <= 0) return "";
  const at = new Date(atMs);
  const hours = String(at.getHours()).padStart(2, "0");
  const minutes = String(at.getMinutes()).padStart(2, "0");
  return `${hours}:${minutes}`;
}

/** One line for the panel's header: which program and session the page is from. */
export function header(chat, title = "Coordinator") {
  if (!chat?.program) return title;
  if (!chat?.session) return `${chat.program} · no session yet`;
  return `${chat.program} · ${cut(chat.session, 24)}`;
}

/** The cursor the next request asks from. */
export function nextCursor(chat) {
  return chat?.cursor ?? "";
}

// ---------------------------------------------------------------------------
// The full-size chat (M11 U4): the task thread's Chat view and a pane's Chat
// view. Everything below is pure, so a fixture tests it without a window.

/** Shepherdr's fixed words for the timeline (`core/chat-view.js` `WORDS`). */
export const WORDS = {
  top: "Start of conversation",
  older: "Load earlier messages",
  loadingOlder: "Loading earlier…",
  showMore: "Show more",
  showLess: "Show less",
  emptyTitle: "No messages yet",
  emptyTask: "The agent's conversation shows here as it writes it.",
  lostTask: "This tab lost its task. Open the task from the board again.",
  emptyCoordinator: "The coordinator plans the work and keeps you posted.",
  coordinatorDown:
    "shprd's coordinator isn't running, so a message has nowhere to go. Open it or start it below; nothing is sent to any other assistant.",
};

/**
 * What the coordinator's chat says when shprd's own coordinator is not running
 * (`GET /api/state`'s `live_agents` holds none). Only shprd's agents are listed
 * there, so another product's Assistant in the space never counts; the chat
 * never falls through to it. A coordinator whose process is alive reads as up
 * whatever word its state has between two turns (pi reads `done` there): only
 * an ended one (`ended_ms`) is down. `null` when one runs, or when the state does not
 * say (an older service, or nothing read yet).
 */
export function coordinatorDown(space, state) {
  if (space !== COORDINATOR || !Array.isArray(state?.live_agents)) return null;
  const running = state.live_agents.some(
    (agent) => agent.role === "coordinator" && !agent.ended_ms,
  );
  return running ? null : WORDS.coordinatorDown;
}

/**
 * A reply folds when it would run past [`FOLD_TALL`] lines, to its first [`FOLD`]
 * (Shepherdr `mods/chat/main.js:128`, `FOLD = 20, FOLD_TALL = 28`).
 */
export const FOLD = 20;
export const FOLD_TALL = 28;

/** About how many characters fit on a line of a bubble, for the line estimate. */
export const LINE_CHARS = 64;

/** About how many lines `text` takes: each line wraps at [`LINE_CHARS`]. */
export function lineCount(text, width = LINE_CHARS) {
  return String(text ?? "")
    .split("\n")
    .reduce((sum, line) => sum + Math.max(1, Math.ceil(line.length / Math.max(8, width))), 0);
}

/**
 * What a bubble draws: the whole reply, or its first lines and a "Show more".
 *
 * `open` is the person's pick for this message. A reply under [`FOLD_TALL`]
 * lines is never folded, so a short one has no toggle at all.
 */
export function folding(text, open = false, width = LINE_CHARS) {
  const words = String(text ?? "");
  if (open || lineCount(words, width) <= FOLD_TALL) {
    return { text: words, foldable: lineCount(words, width) > FOLD_TALL, folded: false };
  }
  const out = [];
  let room = FOLD;
  for (const line of words.split("\n")) {
    if (room <= 0) break;
    const n = Math.max(1, Math.ceil(line.length / Math.max(8, width)));
    out.push(n > room ? line.slice(0, room * width) : line);
    room -= n;
  }
  return { text: out.join("\n"), foldable: true, folded: true };
}

/**
 * Words as markdown that shows them as written (Shepherdr `core/chat-view.js`
 * `literal`): a `<` or an `&` the author typed is a character, not markup. Code,
 * fenced or inline, is left alone.
 */
export function literal(text) {
  return String(text ?? "")
    .split(/(```[\s\S]*?(?:```|$)|`[^`\n]*`)/)
    .map((part, i) => (i % 2 ? part : part.replace(/</g, "\\<").replace(/&(?=#?\w+;)/g, "\\&")))
    .join("");
}

/**
 * The person's own words: line breaks they typed stay breaks (markdown joins
 * single lines), and markup stays text. Fenced code keeps its own lines.
 */
export function typed(text) {
  return literal(
    String(text ?? "")
      .split(/(```[\s\S]*?(?:```|$))/)
      .map((part, i) => (i % 2 ? part : part.replace(/([^\n])\n(?!\n)/g, "$1  \n")))
      .join(""),
  );
}

/** The markdown a message is drawn from: an agent's is escaped as markup text. */
export function markdownOf(message, text = message?.text) {
  return mine(message) ? typed(text) : literal(text);
}

/** How long a copy icon shows its check (ms). */
export const COPIED_MS = 2_000;

/**
 * A message's text as the parts a bubble draws: `{ kind: "prose", text }` for
 * words (drawn as markdown), and `{ kind: "code", text, copy }` for a fenced code
 * block or a line that is nothing but one inline command. `text` is the markdown
 * to draw; `copy` is exactly what the copy icon puts on the clipboard: the block's
 * own lines, no fence markers and no newline added. An unclosed fence (a reply
 * still arriving) runs to the end.
 */
export function segments(text) {
  const out = [];
  const prose = [];
  const flush = () => {
    if (prose.length > 0) out.push({ kind: "prose", text: prose.join("\n") });
    prose.length = 0;
  };
  const lines = String(text ?? "").split("\n");
  for (let i = 0; i < lines.length; i += 1) {
    const open = /^ {0,3}(`{3,})[^`]*$/.exec(lines[i]);
    if (open) {
      const close = new RegExp(`^ {0,3}\`{${open[1].length},}\\s*$`);
      let end = i + 1;
      while (end < lines.length && !close.test(lines[end])) end += 1;
      flush();
      out.push({ kind: "code", text: lines.slice(i, Math.min(end + 1, lines.length)).join("\n"), copy: lines.slice(i + 1, end).join("\n") });
      i = end;
      continue;
    }
    const inline = /^\s*`([^`\n]+)`\s*$/.exec(lines[i]);
    if (inline) {
      flush();
      out.push({ kind: "code", text: lines[i].trim(), copy: inline[1] });
      continue;
    }
    prose.push(lines[i]);
  }
  flush();
  return out;
}

/** Whether a link a bubble holds may be opened: web pages only. */
export function safeLink(url) {
  return /^https?:\/\/[^\s]+$/i.test(String(url ?? "").trim());
}

/** A stable key for a message, for its fold state and its row. */
export function messageKey(message) {
  // The length is in the key: an echo marked failed grows by a line, and a window that keys its drawn text by this must draw it again.
  const text = String(message?.text ?? "");
  return `m:${message?.at_ms ?? "-"}:${message?.role}:${text.length}:${text.slice(0, 24)}`;
}

/**
 * The messages in the order they happened: each timestamped message sits by its time, so a message the
 * person sent while the agent was mid-turn (Claude Code records it after the reply it interrupted, stamped
 * with the send time) shows between the steps written before and after it. A message with no time stays right
 * after the message before it; equal times keep the record's order, so the order is stable as a turn streams in. Nothing
 * is added or dropped.
 */
export function inTimeOrder(messages) {
  const list = messages ?? [];
  let last = -Infinity;
  return list
    .map((message, at) => {
      if (typeof message?.at_ms === "number") last = message.at_ms;
      return { message, at, time: last };
    })
    .sort((a, b) => a.time - b.time || a.at - b.at)
    .map((entry) => entry.message);
}

/**
 * The timeline: the conversation's messages with the cards that are waiting for
 * an answer among them, every row a direct child of the scroll area.
 *
 * A card with a time sits before the first message written after it; a card
 * without one (an escalation) and any card newer than the last message end the
 * timeline, which is where the newest thing is.
 *
 * Rows: `{ kind: "top" | "message" | "tools" | "card", key, ... }`. A `tools` row
 * holds a whole run of tool calls (`calls`), drawn folded as [`toolsSummary`].
 */
export function timeline(chat, cards = []) {
  const rows = [];
  const messages = inTimeOrder(chat?.messages);
  const waiting = cards.slice().sort((a, b) => (a.at ?? Infinity) - (b.at ?? Infinity));
  let next = 0;
  if (chat?.older) rows.push({ kind: "older", key: "older" });
  else if (!chat?.more && messages.length > 0) rows.push({ kind: "top", key: "top" });
  for (const message of messages) {
    while (next < waiting.length && waiting[next].at !== null && message.at_ms !== null && waiting[next].at < message.at_ms) {
      rows.push({ kind: "card", key: waiting[next].id, card: waiting[next] });
      next += 1;
    }
    if (message.text.trim() !== "" || message.attachments.length > 0 || message.tools.length === 0) {
      rows.push({ kind: "message", key: messageKey(message), message: { ...message, tools: [] } });
    }
    if (message.tools.length > 0) {
      // A run of tool calls is one folded row, however many replies it spans: a
      // row of words between two runs ends the first.
      const last = rows[rows.length - 1];
      if (last?.kind === "tools") last.calls.push(...message.tools);
      else rows.push({ kind: "tools", key: `tools:${messageKey(message)}`, calls: message.tools.slice() });
    }
  }
  for (; next < waiting.length; next += 1) {
    rows.push({ kind: "card", key: waiting[next].id, card: waiting[next] });
  }
  return rows;
}

/**
 * The newest row of a timeline as `{ key, size }` (size: its text length, calls
 * or attachments), or null. A window that is full slides instead of growing, so
 * the newest row's key, not the row count, says a message came in.
 */
export function tailOf(rows) {
  const row = [...(rows ?? [])].reverse().find((r) => r.kind !== "older" && r.kind !== "top");
  if (!row) return null;
  const size = row.kind === "message" ? (row.message.text?.length ?? 0) + (row.message.attachments?.length ?? 0) : row.kind === "tools" ? row.calls.length : 0;
  return { key: row.key, size };
}

/** What the newest row did since `prev`: "new" (another key), "grew" (same key, taller) or null. */
export function tailMoved(prev, next) {
  if (!next) return null;
  if (!prev) return "new";
  if (prev.key !== next.key) return "new";
  return next.size > prev.size ? "grew" : null;
}

/** The index of the first card row, or -1: what "open at its card" scrolls to. */
export function firstCard(rows) {
  return rows.findIndex((row) => row.kind === "card");
}

/**
 * Which space a chat shows, from where it is mounted.
 *
 * A chat pane with no `space` prop is the coordinator's — unless the pane's tab
 * is named for a task on the board, in which case it is that task's. The app
 * lists a mod pane with no props at all, and `tab.new` has stored them as a
 * string (see `mods/lib/panel.js:561`), so a task tab restored by the app went
 * back to being the coordinator's: its title said `SHP-12` and its composer sent
 * to the orchestrator. `named` is the task a caller found the tab to be, when it
 * found one.
 */
export function spaceOf({ props = {}, thread = null, named = null, lost = false } = {}) {
  if (props?.space) return String(props.space);
  if (props?.thread) return thread?.task ? String(thread.task) : null;
  if (named) return String(named);
  if (lost) return null;
  return COORDINATOR;
}

/**
 * The chat space a tab belongs to: a task's id in a task's space, `coordinator`
 * in the repository's own, `null` for any other (a plain shell's space).
 */
export function spaceOfTab(tabId, list = [], served = []) {
  const found = (list ?? []).find((space) => (space?.tabs ?? []).some((tab) => tab?.id === tabId));
  if (!found) return null;
  const index = spaceIndex([found], served);
  if (index.coordinator) return COORDINATOR;
  const [task] = [...index.tasks.keys()];
  return task ?? null;
}

/** Whether a tab's name is a task id (`SHP-12`). */
export function looksLikeTask(name) {
  // `SHP-12` and a short prefix with no dash (`T37`): both are ids a repository can choose (D9).
  // Not any word ending in digits: `Terminal2` or `main3` are tab names, not ids.
  const text = String(name ?? "").trim();
  return /^[A-Za-z][A-Za-z0-9]*-\d+$/.test(text) || /^[A-Z]{1,3}\d+$/.test(text);
}

/** The words an empty chat shows, by the space it is for (`lost`: a tab that lost its task). */
export function emptyWords(space, lost = false) {
  if (lost) return WORDS.lostTask;
  return space === COORDINATOR ? WORDS.emptyCoordinator : WORDS.emptyTask;
}

// ---------------------------------------------------------------------------
// The pane's Chat · Terminal switch (Shepherdr `mods/pane-chat/main.js`).

/** The mod a chat pane is. */
export const CHAT_MOD = "shprd-chat";

/**
 * The core label a parked agent carries, naming the chat pane that shows it
 * (Shepherdr's `herdr.chat`; its own word here so the two products never read each
 * other's panes).
 */
export const PARK_LABEL = "shprd.chat";

/** What goes in [`PARK_LABEL`] for a chat pane: its id without a machine. */
export function chatLabel(pane) {
  return pane ? String(pane).split("/").pop() : "";
}

/** The labels shprd puts on an agent's terminal: its task, and what it is for (`worker`, `reviewer`). */
export const TASK_LABEL = "shprd.task";
export const ROLE_LABEL = "shprd.role";

/**
 * The task a tab is the tab of, or null: the tab is named for a task (`openTaskChat`) and an
 * agent terminal carries that task (`shprd.task`). Panes carry no props in the app's list, so
 * the tab's name and the terminals' labels are what a header can read.
 */
export function taskOfTab(tabId, spaces = [], terminals = []) {
  for (const space of spaces ?? []) {
    const tab = (space?.tabs ?? []).find((entry) => entry?.id === tabId);
    if (!tab) continue;
    const name = String(tab.name ?? "").trim();
    if (name === "" || /(^|\/)shprd-coordinator(-|$)/.test(String(tab.id))) return null;
    return (terminals ?? []).some((term) => term?.labels?.[TASK_LABEL] === name) ? name : null;
  }
  return null;
}

/**
 * The live agent terminal of a task: the reviewer's while one runs, else the worker's.
 * Null when none is running.
 */
export function taskTerminal(task, terminals = []) {
  const mine = (terminals ?? []).filter((term) => term?.labels?.[TASK_LABEL] === task && term?.state === "live");
  const reviewer = mine.find((term) => term?.labels?.[ROLE_LABEL] === "reviewer");
  return (reviewer ?? mine[0])?.address ?? null;
}

/** The live agent a chat pane shows: the terminal parked behind it. */
export function agentOf(chat, terminals = []) {
  const wanted = chatLabel(chat);
  const found = (terminals ?? []).find(
    (term) => chatLabel(term?.labels?.[PARK_LABEL]) === wanted && wanted !== "" && term?.state === "live",
  );
  return found?.address ?? null;
}

/**
 * The live coordinator terminal of the space a tab is in, found by what the terminal is
 * (`shprd.role=coordinator`, placed in that space), not by the tab's name or by the chat
 * pane it was parked behind: a reloaded layout gives the chat a new pane id and a tab
 * takes its program's name (`Claude Code`), and neither may take the switch away. With no
 * placement label to match, a lone live coordinator is the one.
 */
export function coordinatorTerminal(tabId, spaces = [], terminals = []) {
  const space = (spaces ?? []).find((entry) => (entry?.tabs ?? []).some((tab) => tab?.id === tabId));
  const mine = (terminals ?? []).filter(
    (term) => term?.state === "live" && term?.labels?.[ROLE_LABEL] === "coordinator",
  );
  const bare = (value) => String(value ?? "").split("/").pop();
  const placed = mine.filter((term) => term?.labels?.["herdr.space"] && space);
  const here = placed.find((term) => bare(term.labels["herdr.space"]) === bare(space.id));
  if (here) return here.address ?? null;
  const unplaced = mine.filter((term) => !term?.labels?.["herdr.space"]);
  return (placed.length === 0 ? unplaced : []).length === 1 ? (unplaced[0].address ?? null) : null;
}

/**
 * What a pane's header offers: whether it is a chat pane, which agent it shows,
 * which space the conversation is, and whether the switch is drawn.
 *
 * An agent's terminal pane switches when the program reports a status (it is an
 * agent) and sits in a space whose chat shprd reads — a task's or the
 * coordinator's. A chat pane switches back while its agent is still running.
 */
export function paneChat({ pane, terminals = [], spaces = [], served = [] } = {}) {
  const chatMode = pane?.mod === CHAT_MOD;
  // A task's tab is named for the task and its agent's terminal carries it (`taskOfTab`):
  // the task's chat, never the coordinator's, whatever space the tab sits in. A pane's own
  // props name the space when the app gives them (a task shown inside the coordinator's tab).
  const tabTask = taskOfTab(pane?.tab, spaces, terminals);
  const own = chatMode && pane?.props?.space ? String(pane.props.space) : null;
  const space = own ?? tabTask ?? spaceOfTab(pane?.tab, spaces, served);
  if (chatMode) {
    const parked = agentOf(pane?.pane, terminals);
    // A task's chat can switch to its agent's terminal even when nothing is parked behind it
    // (the worker has no pane of its own): `taskTab`, and closing it must not end the agent.
    // The coordinator's chat finds its terminal by its role when no park label matches.
    const coordinator = parked === null && tabTask === null && (space === COORDINATOR || (space === null && own === null)) ? coordinatorTerminal(pane?.tab, spaces, terminals) : null;
    const agent = parked ?? coordinator ?? (tabTask ? taskTerminal(tabTask, terminals) : null);
    return { chatMode, agent, space, canSwitch: agent !== null, chatOnly: parked === null && coordinator === null, taskTab: tabTask !== null };
  }
  const agent = pane?.terminal ?? null;
  const reports = pane?.status !== null && pane?.status !== undefined;
  return { chatMode, agent, space, canSwitch: Boolean(agent) && reports && space !== null };
}

/** A chat pane's ✕ asks first, as Shepherdr's does (`core/menus.js` `endAgent`). */
export function endAgent(program) {
  return { ask: `End ${program}?`, cancel: "Cancel", verb: "End agent" };
}

/** What a person reads when the host would not take a send: plain words, not the host's. */
export const SEND_REFUSED = "The agent's terminal didn't take that message. Open the terminal to see what it is waiting on.";

/** The shared key a chat writes to ask its pane to show the agent's terminal (`{space, at}`). */
export const TERMINAL_KEY = "shprd.pane.terminal";

/** The sentence a refused send shows: the host's own wording ("this host refused the send: …") becomes [`SEND_REFUSED`]. */
export function sendWords(text) {
  return /host refused the send/i.test(String(text ?? "")) ? SEND_REFUSED : text;
}
