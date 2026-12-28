// The chat: one agent's conversation as bubbles, with the cards that are waiting
// for an answer in the timeline and a composer that sends a turn.
//
// It is mounted twice, because Shepherdr's chat is (`mods/chat/main.js`):
//
// - **in the task thread** (`props.thread`), where it is the thread's default
//   view. Block props are static, so the task it shows is the one the Tasks panel
//   shares (`tasks.thread`), and it follows that as the person moves between tasks;
// - **in a pane** (`props.space`, `props.terminal`), where `shprd-pane`'s
//   Chat · Terminal switch parked the agent's terminal and opened this in its
//   place. That is the coordinator's chat too: its pane has the same switch.
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `mods/chat/main.js` (the bubble rows: the agent's words at the left on
//   `raised`, the person's at the right in an accent tint, markdown in a text view,
//   tool calls folded under the reply, "Show more" / "Show less" under a long
//   reply, the composer and its round send), `mods/chat/cards.js` (the question,
//   permission and plan cards drawn in the timeline), `core/chat-view.js` (the
//   fixed words and `literal`)
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik
//
// What is shprd's own: the conversation is read from the agent's own record by the
// service (`GET /api/chat`) and a turn is typed into its pane by the service too
// (`POST /api/chat`); the cards are the service's asks and escalations
// (`GET /api/asks`, `GET /api/state`), answered through `POST /api/asks/answer`,
// exactly once. The panel never parses a transcript and never types into a pane.
// Markdown is drawn by the window's own text view, never as HTML: what an agent
// wrote is shown as text, and only a web link may be opened from it.

import { View, div, svg } from "gpui-kit";
import { Input, InputState, ScrollHandle, Textarea, TextareaState, TextView, h_flex, v_flex } from "gpui-base";
import { closeOverlay, exec, knownAgents, nextCommand, openOverlay, panes, props, setShared, shared, spaces, terminals, theme } from "herdr";

import { everyVisible } from "./lib/visible.js";
import { RepoCache, SEND_PROBLEM, UNCHANGED, WRITE_UNKNOWN, activeFolder, after, attach, downNotice, ensureClient, onReadError, press, reason, singleFlight } from "./lib/client.js";
import * as files from "./attach.js";
import { Dictation, available as dictationAvailable } from "./dictate.js";
import { FocusPool } from "./lib/focuspool.js";
import { needsUserKey } from "./lib/userkey.js";
import { button as panelButton, harnessIcons, iconButton, iconFile, openAccept, openSettings, openTaskChat, openThread, popupAt, press as clickPress } from "./lib/panel.js";
import {
  MENU_W,
  PICK_KEY,
  coordinatorRunning,
  menuHeight,
  menusOf,
  pickLabel,
  priorInScope,
  roleSelection,
  planRoleWrites,
  foldRepoSwitch,
  foldUndo,
} from "./lib/settings.js";
import { answeredAsks, errorLine, noticeLine, overlay, read as readOps } from "./lib/optimistic.js";
import { answerBody, cards as cardsOf, dialogAnswers, footer, forSpace, questionCards } from "./lib/asks.js";
import {
  ASKING_KEY,
  COORDINATOR,
  SEND_REFUSED,
  withAsking,
  TERMINAL_KEY,
  taskTerminal,
  sendWords,
  GUTTER,
  bubbleSpan,
  WORDS,
  emptyWords,
  coordinatorDown,
  echoOf,
  empty,
  excerptOf,
  splitQuote,
  clipLines,
  quoteHeight,
  firstCard,
  keyAction,
  lineCount,
  fold,
  foldOlder,
  folding,
  NEAR_TOP,
  WINDOW,
  WINDOW_STEP,
  tailOf,
  tailMoved,
  anchorWindow,
  atBottom,
  growWindow,
  settle,
  shrinkWindow,
  windowed,
  markdownOf,
  segments,
  COPIED_MS,
  mine,
  nextCursor,
  normalize,
  outgoing,
  safeLink,
  nameSent,
  settleEchoes,
  failLatest,
  spaceOf,
  status,
  taskOfTab,
  looksLikeTask,
  timeline,
  toolLine,
  toolsSummary,
  when,
  withEchoes,
} from "./lib/chat.js";
import { RADIUS, TEXT, tone } from "./lib/tokens.js";
import { BEAT_MS, PANE_FLOOR_MS, keyOf, readFeed } from "./lib/feed.js";
import { followDir } from "./lib/watch.js";

/** How often the chat reads the conversation when nothing wakes it, ms. */
const FLOOR_MS = 3000;
/** How often the scroll position is looked at, for the drawn window. */
const SCROLL_MS = 250;
/** How soon after a scroll event (a wheel, a press) or a draw the scroll watch looks again, ms (SHP-49). */
const SCROLL_SOON_MS = 60;
/** How long a scroll event keeps the quick look going, ms. */
const SCROLL_BURST_MS = 1500;
/** How long a scroll the chat asked for itself takes to be laid out. */
const SETTLE_MS = 250;
/** How long a wheel-up holds off the return to following (the view needs a tick to move off the bottom). */
const LET_GO_MS = 250;
/** The scrollbar's width, in px, measured in from the list's right edge. */
const SCROLLBAR_W = 14;

/** True when a mouse event landed on the list's scrollbar strip; unknown geometry is not a grab. */
export function onScrollbar(event) {
  const b = event?.bounds;
  const x = event?.position?.x;
  if (!b || typeof x !== "number" || typeof b.x !== "number" || typeof b.width !== "number") return false;
  return x >= b.x + b.width - SCROLLBAR_W && x <= b.x + b.width;
}

/** A press in the rows older than this is not a drag any more (the release was seen elsewhere). */
const GRAB_MS = 15000;
/** How long the scroll watch leaves a failed older read alone before asking again. */
const OLDER_RETRY_MS = 2000;

/** The longest one read of the service may take before the chat says so, ms. */
const READ_MS = 20000;

/**
 * How often the timer reads the conversation while the window's reader is live, ms.
 * The service pokes the change file when the agent's record grows, and that poke
 * reads it at once; this floor covers a record the service is not watching yet.
 */
const LINKED_FLOOR_MS = 15_000;

/** The longest "Loading…" is drawn for a conversation, ms: after it, the empty chat or the reason. */
const LOADING_MS = 4000;

/** How many pages one refresh takes before leaving the rest to the next look. */
const PAGES = 4;

/** How long the model menu is quiet before its choice is written (it answers on each change), ms. */
const PICK_SETTLE_MS = 1200;

/** How long a restart the person asked for keeps the conversation, ms. */
const KEEP_MS = 10 * 60 * 1000;

/** How many conversations the window keeps, newest first; a thread visits each task. */
const CHATS_KEPT = 12;

/**
 * Drops the oldest conversations from `chats` beyond `kept`, never the one `keep`.
 *
 * A `Map` keeps insertion order, so the front is the oldest visited.
 */
function evict(chats, keep, kept) {
  if (!chats || chats.size <= kept) return;
  for (const key of chats.keys()) {
    if (chats.size <= kept) break;
    if (key !== keep) chats.delete(key);
  }
}

/** A second Enter this close to the first is the same press (the key and the chord's submit), ms. */
const ENTER_DEBOUNCE_MS = 120;

/** Where a restart's conversation waits for the chat pane the restart opens (the old pane is closed with the agent). */
const CARRY_KEY = "shprd.chat.carry";

/** The round buttons in the composer's bottom row, px. */
const ROUND = 28;

/** What the send box says while a question waits above it. */
const QUESTION_WAITING = "A question is waiting above: answer it, and your message is sent after. Your text is kept.";

/** What the send box says when a send ran out of time: it may well have gone. */
const MAY_HAVE_SENT = "shprd did not answer in time, but your message may have gone through. It shows above once the agent takes it; if it does not, send it again.";

/** What a card says when its answer is turned away because the task still has an answer going out. */
const ANSWER_BUSY = "Your last answer on this task is still being sent. Wait a moment and press again. Your text is kept.";

/** How long a just-answered terminal question stays hidden while the record catches up. */
const ANSWER_GRACE_MS = 6000;
/** How long a card says "You chose: …" before a card the service still lists draws its buttons again, ms (ND23). */
const CHOSE_HOLD_MS = 5000;

/** What an answered terminal question's card says once the record should have caught up but has not. */
const ANSWER_WAITING = "Sent, waiting for the agent: this dialog is not answered twice.";

/** How long the card the Needs you pill took the person to stays outlined. */
const LIT_MS = 2500;

/** The shared key the pane's Needs you pill writes to take the chat to its card. */
const FOCUS_KEY = "shprd.chat.focus";
const COMPOSER_KEY = "shprd.chat.composer";


/** The Reply action's accessible label (its tooltip, and what a screen reader names it). */
const REPLY_LABEL = "Reply to this message";

export default class Chat extends View {
  init(_props, cx) {
    this.cx = cx;
    /** Focus handles, made here and in event handlers only: Herdr refuses `cx.focus_handle()` during render. */
    this.handles = new FocusPool(() => cx.focus_handle(), 2);
    this.handleSlot = 0;
    this.ensureHandles(WINDOW);
    /** The pane's width as the window reports it; Shepherdr starts at 600 too. */
    this.width = 600;
    this.thread = props()?.thread === true;
    this.fixed = props()?.space ?? null;
    this.space = this.wanted();
    this.chat = empty(this.space ?? COORDINATOR);
    // Each conversation (repository + agent) is kept for the window's life, so
    // coming back to one shows it at once and the read only adds what is new; one
    // never read says "Loading…", not "No messages yet".
    this.keys = new RepoCache();
    this.chats = new Map();
    this.loaded = new Set();
    this.slot = this.slotKey();
    this.slotSince = Date.now();
    this.state = null;
    this.asks = null;
    this.client = null;
    this.failure = null;
    // A refused send keeps its words and its reason until the next send: the
    // reads that follow would otherwise clear the line before a person read it.
    this.refusal = null;
    /** What shprd did first on the last send (made the folder a repository). */
    this.notice = null;
    this.sending = false;
    /** Messages opened with "Show more", by key. */
    this.opened = new Set();
    /** The card whose free-text box is open, the card with an answer in flight,
     * and what the service said to a refused answer. */
    this.typing = null;
    this.answering = null;
    this.answerRefusal = null;
    /** The dialog's answers so far: `{ id, picks: [[n…]…], inputs: [InputState…] }`, made when its cards first show. */
    this.dlg = null;
    /** The terminal question just answered (its id), so its card does not come back before the record catches up. */
    this.answeredQ = null;
    /** When it was answered: the keys are pressed blind, so a question the record still shows pending after `ANSWER_GRACE_MS` was not taken, and its card returns. */
    this.answeredAt = 0;
    /** Until when the card a Needs you pill took the person to is outlined. */
    this.litUntil = 0;
    /** The conversation whose typed message waits for a question to be answered. */
    this.holdSend = null;
    /** The last "take me to the card" request this chat acted on (the pane's Needs you pill). */
    this.focusSeen = null;
    /** The last "take the keyboard" request this chat acted on (a task tab just opened by a click). */
    this.composerSeen = null;
    /** The buttons pressed, by card id: `{label, busy, phase: "busy" | "chose"}`. */
    this.pressed = new Map();
    /** The card whose Drop is waiting for its second press. */
    this.confirming = null;
    this.draft = null;
    this.scroll = ScrollHandle.new();
    this.pinned = "bottom";
    this.drawn = { rows: 0, cards: 0 };
    // The drawn window: how many of the newest messages are rows, which message
    // is its top (so messages coming in at the end do not move it), and whether
    // the person is at the bottom (they follow new messages) or scrolled up.
    this.win = WINDOW;
    this.topMsg = null;
    this.following = true;
    /** The row key that stays put when rows are drawn above it (set when the window grows). */
    this.hold = null;
    /** Until when a scroll the chat asked for itself (a window grown above) is still settling. */
    this.settleUntil = 0;
    /** SHP-303: until when a wheel-up just let go of the bottom, so the next tick does not take it back. */
    this.letGoUntil = 0;
    /** SHP-303: a press inside the rows (the scrollbar's thumb is one): a drag that ends away from the bottom lets go. */
    this.grabbedAt = 0;
    this.pressedAt = 0;
    this.lastRead = null;
    this.loading = false;
    this.loadedAt = Date.now();
    // A text area, because the person pastes whole prompts: Enter sends, Shift+Enter
    // is a new line, and the line breaks they typed reach the agent.
    this.input = TextareaState.new({ placeholder: this.placeholder() });
    this.input.set_rows?.(1);
    this.inputRows = 1;
    // The text area's own `submit` is Ctrl/Cmd+Enter only: a plain Enter never reached
    // it and was a new line (SHPR-84). Enter is taken before the text area sees it, in
    // the composer's `on_key_down`; this stays for the chord, and `enter` makes the two
    // never send twice.
    this.input.on("submit", (e) => {
      if (!e?.shift) this.enter();
    });
    this.input.on?.("focus", (_e, cx) => {
      this.boxFocused = true;
      cx?.notify?.();
    });
    this.input.on?.("blur", (_e, cx) => {
      this.boxFocused = false;
      cx?.notify?.();
    });
    // A paste with no text (an image, copied files) becomes attachments.
    this.input.on?.("paste_other", (_e, cx) => cx.spawn(async (cx2) => {
      try {
        const got = await files.fromClipboard();
        if (got.length > 0) this.addFiles(got);
      } catch (err) {
        this.fileError = String(err?.message ?? err);
      }
      cx2.notify();
    }));
    /** What the person attached to the message being written: `{ path, name, image, temp }`. */
    this.files = [];
    /** The message the next send replies to: `{ author, excerpt, key }`, or null. */
    this.quote = null;
    /** The row the pointer is over (its Reply action shows), or null. */
    this.hoverKey = null;
    this.fileError = null;
    this.boxFocused = false;
    this.enterAt = 0;
    this.stopping = false;
    // Dictation: the mic is drawn only where Shepherdr's recorder is installed.
    this.dict = new Dictation("chat");
    this.micOn = false;
    this.level = 0;
    dictationAvailable().then((ok) => {
      this.micOn = ok;
      cx.notify();
    });
    // The model picker: the settings the coordinator runs on and the roster of what it
    // may run, read from the service (Settings → Agents → Assistant reads the same).
    this.doc = null;
    this.roster = null;
    this.menus = null;
    this.icons = {};
    this.rosterAsked = false;
    this.pickRec = { at: null };
    this.popup = null;
    this.lastReply = shared(PICK_KEY)?.at ?? null;
    this.picked = null;
    this.switching = null;
    /** Why the next new session continues this conversation (a restart the person asked for). */
    this.keep = null;
    this.refresh();
    // The conversation's own floor: an agent's transcript moves with no ledger write, so
    // the chat page is read on it. The board and its asks are not (D18): they are read
    // when the window's one reader says the board moved (`lib/feed.js`), on [`beat`].
    everyVisible(cx, FLOOR_MS, (cx) => this.refresh(cx, "floor"));
    everyVisible(cx, BEAT_MS, (cx) => this.beat(cx));
    // The scroll area tells a mod where it is but not when it moves. The look is event-driven
    // (SHP-49): a wheel, a press, a release and a draw that moved the rows start a short burst of
    // quick looks (`scrollSoon`), and a slow floor catches what no event reports (a scrollbar drag).
    everyVisible(cx, SCROLL_MS, () => this.watchScroll());
    // The app's way into a focusable mod (`herdr-app do shprd-chat.<command>`, the palette, a
    // key): one command at a time. A live check has no pointer or keyboard for the window, so
    // these press the composer's own handlers by name; each is the function the key or the
    // click calls, never another path.
    cx.spawn(async (cx2) => {
      for (;;) {
        const command = await nextCommand();
        if (typeof command === "string") this.command(command, cx2);
      }
    });
  }

  /**
   * One command by name: `focus` (the keyboard goes to the box), `type:<words>` (as typing),
   * `enter` (what the Enter key calls), `quote[:<n>]` (reply to the n-th newest message, as Reply and Alt+R do), `unquote` (cancel the reply, as the × and Esc do), `send` (what the send button calls), `attach:<path>`,
   * `menu` (the model menu), `pick:<agent>:<model>[:<effort>]` (what the menu's answer does),
   * `terminal` (the Terminal view of the switch), `choose:<n>` and `reply:<words>` (press the waiting terminal question's n-th button, or answer it
   * with words, as the card's own button and Send do), `button:<label>` (press the shown card's button of that name, as a click does), `stop`, `mic`.
   */
  command(command, cx) {
    const [name, ...rest] = command.split(":");
    const arg = rest.join(":");
    if (name === "focus") this.input.focus();
    else if (name === "type") this.input.replace(arg);
    else if (name === "enter") this.enter();
    else if (name === "send") this.send();
    else if (name === "quote") this.replyTo(Number(arg) || 1);
    else if (name === "unquote") this.cancelQuote();
    else if (name === "attach") this.addFiles(files.entries([arg]));
    else if (name === "menu") this.openModelMenu(this.pickRec.at ?? null);
    else if (name === "pick") {
      const [agent, model, effort] = arg.split(":");
      this.picked = { value: { agent, model, effort: effort || null, fast: false, perm: null }, stamp: 0 };
      this.applyPick();
    } else if (name === "choose") this.pressShown(Number(arg));
    else if (name === "reply") this.pressShown(null, arg);
    else if (name === "button") this.pressLabel(arg);
    else if (name === "terminal") this.showTerminal();
    else if (name === "stop") this.stop();
    else if (name === "mic") this.toggleDictation();
    cx?.notify?.();
  }

  /**
   * The space to show now: the thread's task (it moves), a pane's own, the task
   * its tab is named for, or else the coordinator's.
   *
   * The last two are what stops a task tab whose props the app lost (`panes()`
   * lists a mod pane with no props at all, and `tab.new` stored them as a string
   * once) from showing, and sending to, the coordinator's conversation while its
   * title says `SHP-12` (D9).
   */
  wanted() {
    return spaceOf({
      props: { ...props(), space: this.fixed, thread: this.thread },
      thread: shared("tasks.thread"),
      named: this.namedTask(),
      lost: this.lostTab(),
    });
  }

  /**
   * Whether this pane's tab is a task's by name but no task of the board can be found for it,
   * so it must say so rather than show the coordinator's chat (D9).
   */
  lostTab() {
    if (this.thread || this.fixed) return false;
    const tab = this.ownTab();
    if (!tab || /(^|\/)shprd-coordinator(-|$)/.test(String(tab.id))) return false;
    return looksLikeTask(tab.name) && !this.namedTask();
  }

  /** The task this pane's own tab is named for, when it is one's tab. */
  namedTask() {
    if (this.thread) return null;
    if (this.fixed && this.fixed !== COORDINATOR) return this.fixed;
    const tab = this.ownTab();
    const named = tab ? taskOfTab(tab.id, spaces(), terminals()) : null;
    return named ?? null;
  }

  /**
   * The tab this chat pane sits in. `panes()` lists each pane with its `tab`, but the app gives a
   * mod no way to ask which pane it is, so a props-less chat pane is found only when it is the one
   * such pane open; otherwise the shown tab stands in for it (D9).
   */
  ownTab() {
    const mine = (panes() ?? []).filter((pane) => pane?.mod === "shprd-chat" && !pane?.props?.space && !pane?.props?.thread);
    const all = (spaces() ?? []).flatMap((space) => space?.tabs ?? []);
    if (mine.length === 1) {
      const found = all.find((entry) => entry?.id === mine[0].tab);
      if (found) return found;
    }
    const active = (spaces() ?? []).find((space) => space?.active);
    return (active?.tabs ?? []).find((entry) => entry?.active) ?? null;
  }

  /** The composer's hint, by whose chat this is. */
  placeholder() {
    return this.space === COORDINATOR || this.space === null ? "Message the coordinator" : "Message the agent";
  }

  /**
   * The thread follows the task the Tasks panel has open. A different task is a
   * different conversation, so what was read is dropped and the first page asked
   * for again; the newest card, if any, is what it opens on.
   */
  follow_space() {
    const next = this.wanted();
    // Opening the same task again (a needs-you row, a toast) is a new open: it
    // lands on the card again.
    const at = this.thread ? (shared("tasks.thread")?.at ?? null) : null;
    if (next === this.space) {
      if (at !== this.openedAt) {
        this.openedAt = at;
        this.pinned = "card";
      }
      return;
    }
    this.openedAt = at;
    this.space = next;
    this.forget();
    this.pinned = "card";
    this.refresh();
  }

  /**
   * Reads the pages after the cursor and the cards, then shows them.
   *
   * A service that restarted has a new `id`, and its agent's record is a new one
   * too: `attach` notices the restart and the chat starts over from its first
   * page instead of asking a new service for a cursor it never wrote (M10 gate
   * bug 5). A read that answers nothing is a failure, so a dead port is looked
   * for again rather than kept.
   */
  refresh(cx = this.cx, why = "ask") {
    // Anything but the timer, a paint or the reader's token (a send, a switch, an
    // answer) reads the conversation whatever its floor says.
    if (why === "ask") this.chatDue = true;
    // One read at a time: a refresh asked for while another runs is folded into
    // one more run after it, never started beside it.
    return singleFlight(this, () => this.bounded(cx));
  }

  /**
   * One read that cannot hang the chat: a call that never settles would keep the
   * one read in flight for ever (and with it "Loading…"), so after [`READ_MS`] the
   * read is given up as a failure, the client is forgotten and the next beat
   * looks again.
   */
  async bounded(cx) {
    const start = Date.now();
    // The clock `revalidate` looks at moves when a read starts, whoever started it
    // (the timer, a token, a paint), and again when it ends (D18).
    this.loadedAt = start;
    // Each read has a generation; a read given up on is stale and changes nothing
    // if it ever finishes (a newer read owns the state by then).
    this.gen = (this.gen ?? 0) + 1;
    const read = this.readOnce(cx, this.gen).then(() => "done");
    // The deadline is on the copy's one shared clock and is cancelled when the read
    // answers: a `cx.sleep(READ_MS)` per read stayed outstanding for 20 s after it,
    // one per read, against the runtime's limit of host tasks (D18, `after` in
    // `lib/client.js`).
    const deadline = typeof cx?.sleep === "function" ? after((ms) => cx.sleep(ms), READ_MS) : null;
    // A clock that fires early (a stub's) is not a read that took too long.
    const gave = (deadline?.promise ?? new Promise(() => {})).then(() => (Date.now() - start >= READ_MS - 100 ? "late" : "early"));
    try {
      let outcome = await Promise.race([read, gave]);
      if (outcome === "early") outcome = await read;
      if (outcome === "late") {
        // The client stays: `attach` swaps it when `service.json` names a new service (D2).
        this.gen += 1;
        this.failure = downNotice();
        cx.notify();
      }
    } finally {
      deadline?.cancel();
      // Every read moves the clock `revalidate` looks at, the timer's too: a paint after
      // a timer's read is not a reason for a second one (D18).
      this.loadedAt = Date.now();
    }
  }

  /** One read of the service and one repaint; [`refresh`] is what callers use. */
  async readOnce(cx, gen = this.gen) {
    const space = this.space;
    const stale = () => gen !== this.gen;
    try {
      const next = await attach(this.client, { wait: (ms) => cx.sleep(ms) });
      if (stale()) return;
      if (!next.client) {
        this.client = null;
        this.failure = downNotice();
        cx.notify();
        return;
      }
      this.failure = null;
      if (next.restarted) {
        // The same service shown for another repository keeps every conversation;
        // a service that restarted wrote none of the cursors held.
        // A restart keeps the conversations too: the cursors are positions in the transcript,
        // which a restarted service still has (ND24); only another repository's switch clears.
        this.forget(false);
      }
      // The board is one slot: another repository's cards are not drawn in this one's chat.
      const folder = next.client.folder ?? null;
      if (this.boardFolder !== undefined && this.boardFolder !== folder) {
        this.state = null;
        this.asks = null;
        this.boardDue = true;
      }
      this.boardFolder = folder;
      this.client = next.client;
      this.carry();
      // The conversation this read is for: a switch of space while it runs makes
      // its answer another conversation's, which is not folded into this one.
      if (this.slot !== undefined && this.slotKey() !== this.slot) this.forget(false);
      const slot = this.slot;
      const chatDue = this.chatDue === true;
      this.chatDue = false;
      // With the reader's token live, the record's growth arrives as a poke (above):
      // the timer's own look at the conversation is a slow floor then, not every 3 s.
      const linked = readFeed()?.sid === this.client.id();
      const floorDue = Date.now() - (this.chatAt ?? 0) >= (linked ? LINKED_FLOOR_MS : FLOOR_MS) - 100;
      const held = this.chat !== null && this.loaded?.has(slot);
      const boardOnly = held && !chatDue && (this.boardOnly === true || !floorDue);
      this.boardOnly = false;
      if (!boardOnly) this.chatAt = Date.now();
      // The conversation first: it is what the person is looking at. The board,
      // the asks and the model are read beside each other afterwards, not in series.
      if (space !== null && !boardOnly) {
        // `more` means the page filled up: a long conversation arrives over a few
        // calls rather than one slow one, and the next timer catches any left over.
        for (let page = 0; page < PAGES; page += 1) {
          if (!(await this.pull(space, slot, stale))) return;
          if (!this.chat.more) break;
        }
        cx.notify();
        this.releaseHeld(slot);
      }
      // The board (which carries the asks) only when the reader said it moved, on a slow
      // floor of its own, or when none is held: a conditional read, so an unchanged board
      // is a 304 with no body (D17, D18).
      const boardDue = this.boardDue || this.state === null || next.restarted || Date.now() - (this.boardAt ?? 0) >= PANE_FLOOR_MS;
      this.boardDue = false;
      const [board] = await Promise.all([
        boardDue ? this.client.state(this.state?.version ?? null) : Promise.resolve(UNCHANGED),
        this.readModel(cx, space),
      ]);
      if (stale()) return;
      if (boardDue) this.boardAt = Date.now();
      if (board !== UNCHANGED) {
        this.state = board;
        this.asks = { asks: Array.isArray(board?.asks) ? board.asks : [] };
      }
      this.failure = null;
      if (space === this.space && slot === this.slot) this.loaded?.add(slot);
    } catch (err) {
      if (stale()) return;
      // What was due is still due: the next read asks again.
      this.boardDue = true;
      // A slow read keeps the client; a restarted service is noticed by `attach` (D2).
      onReadError(this, err);
    }
    this.syncDialog();
    cx.notify();
  }

  /**
   * Reads one page of the conversation and folds it in. It answers `false` when the
   * answer is not for the conversation shown any more (another task, a newer read).
   *
   * A page is only folded when the cursor it was asked from is still the chat's:
   * a read after a send runs beside the timer's, and the same page folded twice
   * would show every message twice.
   */
  async pull(space, slot, stale = () => false) {
    const asked = nextCursor(this.chat);
    const answer = await this.client.call(
      "GET",
      `/api/chat?space=${encodeURIComponent(space)}&since=${encodeURIComponent(asked)}`,
      { strict: true },
    );
    // The person moved to another task while this was in flight: this answer
    // is for the one they left.
    if (space !== this.space || slot !== this.slot || stale()) return false;
    if (nextCursor(this.chat) !== asked) return true;
    const was = this.chat.session;
    const keep = this.keep ?? null;
    const hereEchoes = (this.echoes ?? []).filter((echo) => echo.slot === slot);
    // A message the person sent keeps the file names they saw, not the stored copy's.
    const named = answer?.messages ? { ...answer, messages: nameSent(hereEchoes, answer.messages) } : answer;
    this.chat = fold(this.chat, named, keep !== null && Date.now() < keep.until ? keep.text : null);
    // The question just answered is over, even while the record has not said so yet.
    if (this.chat.question && this.answered(this.chat.question.id)) this.chat = { ...this.chat, question: null };
    this.syncDialog();
    this.syncHandles();
    if (keep !== null && (this.chat.session !== was || Date.now() >= keep.until)) this.keep = null;
    // A turn the transcript now holds is no longer an echo; a restart of the agent
    // starts another conversation, which no echo of the old one belongs to.
    // Only this conversation's echoes: another task's echo is not settled by this one's lines.
    const here = (this.echoes ?? []).filter((echo) => echo.slot === slot);
    const others = (this.echoes ?? []).filter((echo) => echo.slot !== slot);
    this.echoes = [...others, ...settleEchoes(here, answer?.messages ?? [])];
    if (this.chat.session !== was && was !== null) this.echoes = (this.echoes ?? []).filter((echo) => echo.slot !== slot);
    // The service accepted the message and then could not type it: say so in
    // any chat, mark the echo failed and give the words back to the composer.
    if (typeof answer?.failure === "string" && answer.failure !== "") {
      const lost = failLatest(this.echoes, slot);
      this.echoes = lost.echoes;
      if (lost.words !== null) {
        const now = this.input.value();
        this.input.set_value(now.trim() === "" ? lost.words : `${lost.words}\n${now}`);
      }
      this.refusal = answer.failure;
    }
    return true;
  }

  /**
   * Reads the page of messages before the oldest shown and puts it in front.
   * One at a time; the forward cursor and the echoes are not touched, and a page
   * that arrives after the person moved on is dropped.
   */
  async loadOlder() {
    const space = this.space;
    const slot = this.slot;
    const older = this.chat?.older;
    if (space === null || !this.client || !older || this.loadingOlder) return;
    this.loadingOlder = true;
    this.cx.notify();
    try {
      const answer = await this.client.call(
        "GET",
        `/api/chat?space=${encodeURIComponent(space)}&since=${encodeURIComponent(nextCursor(this.chat))}&before=${encodeURIComponent(older)}`,
        { strict: true },
      );
      if (space !== this.space || slot !== this.slot || this.chat?.older !== older) {
        this.olderRetryAt = Date.now() + OLDER_RETRY_MS;
        return;
      }
      this.chat = foldOlder(this.chat, answer);
      this.syncHandles();
      this.cx.notify();
    } catch {
      // The timer's read reports a service that is down; the row stays to retry, and
      // the scroll watch waits a little before asking again instead of every tick.
      this.olderRetryAt = Date.now() + OLDER_RETRY_MS;
    } finally {
      this.loadingOlder = false;
      this.cx.notify();
    }
  }

  /**
   * After a send the transcript may not hold the turn yet: read just the chat page
   * (not the board and the asks) soon, and again a little later, until the echo is
   * confirmed. The 3 s timer is only the fallback.
   */
  follow_up(delays = [120, 300, 700, 1000]) {
    const slot = this.slot;
    const space = this.space;
    if (space === null || !this.client) return;
    // Fast only while an answer is awaited: the echo is not yet in the record, or
    // the newest message is still the person's (the agent has not replied).
    const waiting = () =>
      (this.echoes ?? []).some((echo) => echo.slot === slot && echo.sent) ||
      (this.chat?.messages ?? []).at(-1)?.role === "user";
    const until = Date.now() + 90_000;
    const step = async (at) => {
      if (Date.now() > until || !waiting() || slot !== this.slot || !this.client) return;
      try {
        if (await this.pull(space, slot)) this.cx.notify();
      } catch {
        // The timer's read reports a service that is down.
      }
      if (waiting()) this.cx.timer?.after?.(delays[Math.min(at + 1, delays.length - 1)], () => step(at + 1));
    };
    this.cx.timer?.after?.(delays[0], () => step(0));
  }

  /** The echoes of the conversation shown. */
  myEchoes() {
    return (this.echoes ?? []).filter((echo) => echo.slot === this.slot);
  }

  /**
   * A restart the person asked for (the model menu) closes the coordinator's pane and opens
   * a new one, so the conversation is handed over in shared state: this takes it, once, into
   * an empty chat of the same folder, followed by the line saying why it changed hands.
   */
  carry() {
    if (this.space !== COORDINATOR || (this.chat?.messages ?? []).length > 0) return;
    const held = shared(CARRY_KEY);
    if (!held || Date.now() - held.at > KEEP_MS || held.folder !== (this.client?.folder ?? null)) return;
    setShared(CARRY_KEY, null);
    const note = normalize({ role: "news", text: String(held.text ?? ""), tools: [], at_ms: held.at });
    this.chat = { ...this.chat, messages: [...(held.messages ?? []), ...(note.text === "" ? [] : [note])] };
    this.syncHandles();
  }

  /** Starts the conversation again: a new record names nothing the old cursor did. */
  forget(reset = false) {
    const now = this.slotKey();
    if (this.chats) {
      if (this.slot !== undefined) this.chats.set(this.slot, { chat: this.chat, opened: this.opened });
      if (reset) {
        this.chats.clear();
        this.loaded.clear();
      } else {
        // Every conversation the person opened is kept so coming back is
        // instant, and a thread visits each task: nothing evicted them, so the
        // window held one conversation per task for its whole life (D22). The
        // newest still win, and the one coming back is never evicted.
        evict(this.chats, now, CHATS_KEPT);
      }
    }
    const kept = this.chats?.get(now) ?? null;
    this.slot = now;
    this.slotSince = Date.now();
    this.chat = settle(kept?.chat) ?? empty(this.space ?? COORDINATOR);
    this.syncDialog();
    this.syncHandles();
    this.win = WINDOW;
    this.topMsg = null;
    this.following = true;
    this.hold = null;
    this.opened = kept?.opened ?? new Set();
    this.quote = null;
    this.hoverKey = null;
    this.refusal = null;
    this.answerRefusal = null;
    this.typing = null;
    this.sending = false;
  }

  /** The key of the conversation shown: the repository's folder and the agent's space. */
  slotKey() {
    return `${this.keys?.key() ?? ""}|${this.space ?? ""}`;
  }

  /**
   * Follows the change file for this chat's own page: the service bumps its `chat`
   * counter when an agent's transcript grows, and only the chat reads that. The
   * window's token carries no such poke (ND20), so the reader, the tab bar and the
   * other panes are left alone while an agent streams.
   */
  followTranscript(cx) {
    const dir = this.client?.dir;
    if (!dir || typeof cx?.spawn !== "function") return;
    followDir(
      this,
      dir,
      (change) => {
        const chat = change.chat ?? null;
        if (this.chatSeen === undefined) {
          this.chatSeen = chat;
          return;
        }
        if (chat === null || chat === this.chatSeen) return;
        this.chatSeen = chat;
        this.chatDue = true;
        this.refresh(cx, "feed");
      },
      { spawn: (work) => cx.spawn(work) },
    );
  }

  /**
   * The chat's short beat: the shared requests it takes (a pick from the model menu,
   * "show the card", "take the keyboard"), here and never from `render`, because a
   * shared write repaints every mod (D19); and the reader's token, which says when
   * the board or the settings moved.
   */
  beat(cx) {
    // Which conversation is shown is worked out here, not in `render`, which a read
    // must not start from (D19): the task the panel opened, or another repository's space.
    if (this.thread || this.fixed === null) this.follow_space();
    // A stale chat catches up here, not from a paint (D19).
    this.revalidate();
    // Another repository's space: its conversation as last read is drawn now and
    // the read adds what is new (the same service, so its cursors still hold).
    if (this.slot !== undefined && this.slotKey() !== this.slot) {
      this.forget(false);
      this.refresh();
    }
    this.followTranscript(cx);
    this.takeReply();
    this.focusCard();
    this.takeComposer();
    const feed = readFeed();
    const key = keyOf(this.client?.folder ?? activeFolder());
    const entry = feed?.boards?.[key] ?? null;
    if (!entry) return;
    const stamp = `${feed.sid}|${key}|${entry.v}|${entry.c ?? ""}`;
    if (stamp === this.feedSeen) return;
    const first = this.feedSeen === undefined;
    this.feedSeen = stamp;
    if (entry.v !== (this.state?.version ?? null) || feed.sid !== (this.client?.id?.() ?? null)) this.boardDue = true;
    // A settings write touches the change file without moving the board: the
    // coordinator's model button reads them again then, and only then.
    const moved = !first && (entry.c ?? null) !== (this.feedStamp ?? null);
    this.feedStamp = entry.c ?? null;
    // Every pass and every ledger write moves the board and bumps the change file
    // together: that is the board's news, read alone, and neither the conversation
    // nor the settings are read for it. The change file moving with the board held
    // is the service's poke for something the board does not carry: the agent's
    // record grew (`hub.poke` in the service's transcript watch) or a settings
    // write. Then the conversation and the settings are read at once (D18, D45).
    if (this.boardDue && !first) this.boardOnly = true;
    else if (moved) {
      this.settingsDue = true;
      this.chatDue = true;
    }
    if (this.boardDue || this.settingsDue || this.chatDue) this.refresh(cx, "feed");
  }

  /**
   * The settings the coordinator runs on, and (once) the roster of programs and models
   * it may run: what the model button shows and its menu lists. Only the coordinator's
   * chat has them; a task's agent is the task's, not a setting of the chat.
   */
  async readModel(cx, space) {
    if (space !== COORDINATOR || !this.client) return;
    // Once, then when the change file says something changed or the model menu opens:
    // not on every read to label one button (D18).
    if (this.doc === null || this.settingsDue) {
      this.settingsDue = false;
      try {
        this.doc = await this.client.settings();
      } catch {
        // The button keeps what it had, and asks again next time.
        this.settingsDue = true;
      }
    }
    if (this.rosterAsked) return;
    this.rosterAsked = true;
    try {
      this.roster = await this.client.roster();
      this.menus = menusOf(this.roster);
    } catch {
      this.rosterAsked = false;
    }
    try {
      this.icons = harnessIcons(await knownAgents());
    } catch {
      // Words only.
    }
    cx?.notify?.();
  }

  /** What the coordinator runs on now: `{ agent, model, effort, fast, perm }`. */
  selection() {
    return this.doc ? roleSelection(this.doc, "coordinator") : null;
  }

  /** The model button's words: "Opus 5.5 · Medium", what is being switched to, or the program. */
  modelWords() {
    if ((this.switching ?? null) !== null) return `Switching to ${this.switching}…`;
    const sel = this.selection();
    if (sel?.agent && this.menus) return pickLabel(this.menus, sel) || sel.agent;
    return sel?.agent ?? this.chat.program ?? "Model";
  }

  /** Opens the model menu (`shprd-models`, the one Settings uses) over the button. */
  openModelMenu(at) {
    const sel = this.selection();
    if (!sel || !this.menus || (this.switching ?? null) !== null) return;
    // What the menu shows is checked against the settings as they are now, read next.
    this.settingsDue = true;
    this.refresh();
    this.closePopup();
    const height = menuHeight(this.menus);
    const place = popupAt(at, MENU_W, height);
    this.popup = openOverlay({
      mod: "shprd-models",
      kind: "popup",
      frame: "none",
      width: MENU_W,
      height,
      at: place,
      props: {
        mode: "models",
        key: this.pickKey,
        current: sel,
        menus: this.menus,
        icons: this.icons,
        width: MENU_W,
        height,
        below: place !== "pointer" && at !== null && place.y > at.y,
        light: false,
        allowNone: false,
        taken: [],
        blocked: {},
        blockedModels: {},
      },
    });
  }

  /** Puts the open model menu away. */
  closePopup() {
    if (this.popup === null) return;
    try {
      closeOverlay(this.popup);
    } catch {
      // Already gone: a click beside it closed it.
    }
    this.popup = null;
  }

  /**
   * The key this chat's model menu answers under: one per chat, so two loaded chats never both
   * take one answer (ND18).
   */
  get pickKey() {
    this.pickKeyOf ??= `chat:coordinator:${Math.random().toString(36).slice(2, 10)}`;
    return this.pickKeyOf;
  }

  /**
   * Takes what the model menu answered. The menu answers on every change (a model, then
   * a level), so the switch waits until the answers stop, then writes them once and
   * restarts the coordinator once. Answers of the Settings window are not this chat's.
   */
  takeReply() {
    const reply = shared(PICK_KEY);
    if (!reply || reply.at === (this.lastReply ?? null) || typeof reply.key !== "string") return;
    this.lastReply = reply.at;
    if (reply.key !== this.pickKey || reply.field !== "selection" || !reply.value) return;
    this.pickSeq = (this.pickSeq ?? 0) + 1;
    const stamp = this.pickSeq;
    this.picked = { value: reply.value, stamp };
    this.cx.timer.after(PICK_SETTLE_MS, () => {
      if (this.picked?.stamp === stamp) this.applyPick();
    });
  }

  /**
   * Switches the coordinator to the picked choice: the same keys Settings → Agents →
   * Assistant writes, for this repository (the service serves one: this space), then a
   * restart, because a running agent takes a new model only that way. The conversation
   * stays on screen with one line saying where it changed hands. A refused write puts
   * back the ones before it.
   */
  async applyPick() {
    const after = this.picked?.value;
    this.picked = null;
    const before = this.selection();
    if (!after || !before || !this.client) return;
    const writes = planRoleWrites(this.doc, "coordinator", before, after, "repo", this.roster).writes;
    if (writes.length === 0) return;
    const label = pickLabel(this.menus, after) || after.model || after.agent;
    this.switching = label;
    this.refusal = null;
    this.refusalNeedsPassword = false;
    this.cx.notify();
    const done = [];
    try {
      for (const write of foldRepoSwitch(writes)) {
        const prior = priorInScope(this.doc, write.key, write.repo);
        await this.client.putSetting(write.key, write.value, write.repo, write.also ?? null);
        done.push({ key: write.key, prior, repo: write.repo });
        for (const more of write.also ?? []) {
          done.push({ key: more.key, prior: priorInScope(this.doc, more.key, write.repo), repo: write.repo });
        }
      }
      this.doc = await this.client.settings();
      if (coordinatorRunning(this.state)) {
        this.keep = { text: `Switched the coordinator to ${label}`, until: Date.now() + KEEP_MS };
        setShared(CARRY_KEY, { folder: this.client.folder ?? null, at: Date.now(), text: this.keep.text, messages: this.chat.messages });
        await this.client.restartCoordinator();
      }
    } catch (err) {
      this.refusal = reason(err);
      this.refusalNeedsPassword = err?.code === "no-user-key";
      for (const write of foldUndo(done)) {
        try {
          await this.client.putSetting(write.key, write.value, write.repo, write.also ?? null);
        } catch {
          // Leave it: the Settings window shows what is stored.
        }
      }
      this.keep = null;
    }
    this.switching = null;
    this.cx.notify();
    this.refresh();
  }

  /**
   * Reply to a message: its author and an excerpt go above the composer, and the
   * next send quotes it. `back` counts from the newest message (1 is the newest).
   */
  replyTo(back = 1) {
    const list = (this.shownRows ?? []).filter((row) => row.kind === "message" && row.message.role !== "news");
    const row = list[list.length - Math.max(1, back)];
    if (row) this.reply(row);
  }

  /** Puts a row's message above the composer as the one being replied to. */
  reply(row) {
    const message = row.message;
    const author = mine(message) ? "You" : this.space === COORDINATOR ? this.coordinatorName() : "Agent";
    this.quote = { author, excerpt: excerptOf(splitQuote(message.text).body), key: row.key };
    this.input.focus();
    this.cx.notify();
  }

  /** Takes the quote off the message being written. */
  cancelQuote() {
    this.quote = null;
    this.input.focus();
    this.cx.notify();
  }

  /** Scrolls to the quoted message, when it is among the rows drawn. */
  showQuoted() {
    const at = (this.shownRows ?? []).findIndex((row) => row.key === this.quote?.key);
    if (at >= 0) {
      this.scroll.scroll_to_item(at);
      this.following = false;
      this.cx.notify();
    }
  }

  /** What the person calls the coordinator (its role's name), for a quote's author. */
  coordinatorName() {
    return "the coordinator";
  }

  /** Adds files to the message being written (a path once). */
  addFiles(list) {
    for (const file of list) {
      if (!this.files.some((held) => held.path === file.path)) this.files.push(file);
    }
    this.fileError = null;
  }

  /** Takes one file off the message. */
  removeFile(index) {
    const [gone] = this.files.splice(index, 1);
    if (gone) files.forget(gone);
    this.cx.notify();
  }

  /** The system's file picker, for the + button. */
  async pickFiles() {
    try {
      const chosen = await files.pick();
      if (chosen.length > 0) this.addFiles(chosen);
    } catch (err) {
      this.fileError = String(err?.message ?? err);
    }
    this.input.focus();
    this.cx.notify();
  }

  /** Enter: sends, once however many ways the key reached here. */
  enter() {
    if (Date.now() - this.enterAt < ENTER_DEBOUNCE_MS) return;
    this.enterAt = Date.now();
    this.send();
  }

  /** The agent shown, when the service lists it as running: the coordinator, or the task's worker. */
  liveAgent() {
    const list = Array.isArray(this.state?.live_agents) ? this.state.live_agents : [];
    return (
      list.find((agent) =>
        !agent.ended_ms && (this.space === COORDINATOR || this.space === null ? agent.role === "coordinator" : agent.task === this.space),
      ) ?? null
    );
  }

  /** Whether the agent shown is working (Esc and the Stop button stop it). */
  working() {
    return this.liveAgent()?.state === "working";
  }

  /** Presses Escape in the agent's pane: what every program takes as "stop". */
  async stop() {
    if (this.stopping) return;
    this.stopping = true;
    this.cx.notify();
    if (!(this.client || (await ensureClient(this)))) {
      this.stopping = false;
      this.refusal = downNotice();
      this.cx.notify();
      return;
    }
    try {
      await this.client.call("POST", "/api/chat/stop", { body: { space: this.space ?? COORDINATOR } });
    } catch (err) {
      this.refusal = reason(err);
    }
    this.stopping = false;
    this.cx.notify();
    this.refresh();
  }

  /** The mic: starts a dictation, or ends it and puts its words in the box. */
  toggleDictation() {
    if (this.dict.state === "idle") {
      this.dict.start();
      this.cx.notify();
      this.cx.spawn(async (cx) => {
        while (this.dict.state === "recording") {
          this.level = await this.dict.level();
          cx.notify();
          await cx.sleep(150);
        }
        cx.notify();
      });
      return;
    }
    if (this.dict.state === "recording") this.finishDictation();
  }

  /** Ends the recording and writes it into the box to edit; nothing is sent by itself. */
  async finishDictation() {
    this.cx.notify();
    const words = await this.dict.stop();
    if (words.trim() !== "") {
      const have = this.input.value();
      this.input.replace(`${have !== "" && !/\s$/.test(have) ? " " : ""}${words.trim()} `);
    }
    this.input.focus();
    this.cx.notify();
  }

  /**
   * Types the composer's words, and any files, into the agent, as the person.
   *
   * The turn shows in the chat and the composer empties before the service has
   * answered (the optimistic echo); the transcript's own copy replaces the echo
   * when it is read back. A refusal takes the echo away and gives the words and
   * files back to the composer, with the reason.
   */
  async send() {
    const quoted = this.quote;
    const body = outgoing(this.space, this.input.value(), this.files ?? [], quoted);
    if (body === null) return;
    if (!(this.client || (await ensureClient(this)))) {
      this.refusal = downNotice();
      this.cx.notify();
      return;
    }
    const slot = this.slot;
    // A question is waiting above: the box keeps the words, says so, and sends
    // them once it is answered (or the person types them as the answer).
    if (this.chat?.question && !this.answered(this.chat.question.id)) {
      this.holdSend = slot;
      this.heldText = this.input.value();
      this.refusal = QUESTION_WAITING;
      this.cx.notify();
      return;
    }
    const taken = this.files ?? [];
    const typed = this.input.value();
    const echo = { ...echoOf(body), slot, typed };
    this.echoes = [...(this.echoes ?? []), echo];
    this.inflight = (this.inflight ?? 0) + 1;
    this.sending = true;
    this.refusal = null;
    this.input.set_value("");
    this.files = [];
    this.quote = null;
    this.fileError = null;
    this.pinned = "bottom";
    this.cx.notify();
    try {
      let reply;
      let sentFiles = taken;
      try {
        reply = await this.client.call("POST", "/api/chat", { body });
      } catch (err) {
        // macOS would not let the service read a file iCloud is still syncing: this window
        // can, so it uploads the bytes and sends once more naming the uploads.
        if (!files.isSyncing(err)) throw err;
        sentFiles = await files.uploadBytes(this.client, taken);
        reply = await this.client.call("POST", "/api/chat", { body: outgoing(this.space, typed, sentFiles, quoted) });
      }
      echo.sent = true;
      // Sent: the service holds its own copies, so a pasted image's temporary file goes.
      for (const file of sentFiles) files.forget(file);
      for (const file of taken) files.forget(file);
      // One plain line about what shprd did first (it made the folder a git
      // repository); it stays above the composer for this conversation.
      if (typeof reply?.notice === "string" && reply.notice !== "") this.notice = reply.notice;
      setShared(SEND_PROBLEM, null);
    } catch (err) {
      // The send ran out of time, so whether it went through is unknown: the service often took
      // it. The echo stays (the transcript's own copy replaces it once the agent shows it) and
      // the box stays empty, so a second press cannot send it twice; the person is told.
      if (err?.code === "no-answer" && err?.message === WRITE_UNKNOWN) {
        echo.sent = true;
        this.refusal = MAY_HAVE_SENT;
        this.inflight -= 1;
        this.sending = this.inflight > 0;
        this.cx.notify();
        this.follow_up();
        this.refresh();
        return;
      }
      // The echo goes, and the words stay in the composer: a refused line is retyped, not lost.
      this.echoes = (this.echoes ?? []).filter((held) => held !== echo);
      if (slot === this.slot) {
        // Words typed while the send was in flight stay; the refused words go back before them.
        const now = this.input.value();
        this.input.set_value(now.trim() === "" ? typed : `${typed}\n${now}`);
        this.files = [...taken, ...(this.files ?? [])];
        if (!this.quote) this.quote = quoted;
      }
      // The service saw a question the page had not shown yet: the same, held.
      if (err?.code === "question_waiting") {
        this.holdSend = slot;
      this.heldText = this.input.value();
        this.holdAfter = Date.now() + FLOOR_MS;
        if (slot === this.slot) this.refusal = QUESTION_WAITING;
        this.inflight -= 1;
        this.sending = this.inflight > 0;
        this.cx.notify();
        this.refresh();
        return;
      }
      const said = sendWords(reason(err));
      // Only the conversation the send came from shows the refusal; the sidebar's
      // foot says the sentence for the folder.
      if (slot === this.slot) this.refusal = said;
      setShared(SEND_PROBLEM, { folder: this.client?.folder ?? activeFolder(), text: said });
    }
    this.inflight -= 1;
    this.sending = this.inflight > 0;
    this.cx.notify();
    if (echo.sent) this.follow_up();
    this.refresh();
  }

  /** Opens or folds one long reply. */
  toggle(key) {
    if (this.opened.has(key)) this.opened.delete(key);
    else this.opened.add(key);
    this.cx.notify();
  }

  /** Opens a link a bubble holds: web pages only, through the system. */
  link(url) {
    if (!safeLink(url)) return;
    exec("open", [url]).catch(() => exec("xdg-open", [url]).catch(() => {}));
  }

  /** Opens the free-text box on a card, making the one input on first use. */
  type(card) {
    this.typing = this.typing === card.id ? null : card.id;
    if (this.typing !== null && !this.draft) {
      this.draft = InputState.new({ placeholder: "Type your answer", value: "" });
    }
    this.answerRefusal = null;
    this.cx.notify();
    // Opening the box gives it the keyboard: without this the keys keep going to
    // the composer that had it. The box is drawn by the render this notify asks
    // for, so the focus is taken again once it is on screen (a mod has no
    // `setTimeout`; the app's timer is the way, as the add-task form does it).
    if (this.typing !== null) {
      const id = this.typing;
      this.draft.focus();
      this.cx.timer?.after?.(50, () => {
        if (this.typing === id) this.draft?.focus();
      });
    }
  }

  /** The buttons pressed so far, by card id (made on first use: a view built piecemeal has none). */
  held() {
    this.pressed ??= new Map();
    return this.pressed;
  }

  /** Shows what a pressed button is doing on its card: its busy word, then what was chosen. */
  mark(card, button, phase, { sticky = false } = {}) {
    const at = Date.now();
    this.held().set(card.id, { label: button?.chose ?? button?.label ?? "", busy: button?.busy ?? "Working\u2026", phase, at, sticky });
    this.cx.notify();
    // A card the service still lists after its button was pressed gets its
    // buttons back (ND23): "You chose" is a short word for a press that retires
    // the card. The terminal question has its own grace (`answered`).
    if (phase === "chose" && !sticky) {
      this.cx.timer?.after?.(CHOSE_HOLD_MS, () => {
        if (this.held().get(card.id)?.at === at) {
          this.held().delete(card.id);
          this.cx.notify();
        }
      });
    }
  }

  /** What a card's pressed button shows now: a "chose" word older than `CHOSE_HOLD_MS` has lapsed, so the card draws its buttons again. */
  pressOf(id) {
    const entry = this.held().get(id) ?? null;
    if (entry && entry.phase === "chose" && !entry.sticky && Date.now() - (entry.at ?? 0) >= CHOSE_HOLD_MS) {
      this.held().delete(id);
      return null;
    }
    return entry;
  }

  /** A refusal puts the card back as it was, with the reason under it. */
  restore(card, text) {
    this.held().delete(card.id);
    this.answerRefusal = this.keyMissing === true ? { card: card.id, text, settings: true } : { card: card.id, text };
    this.keyMissing = false;
    this.answering = null;
    this.cx.notify();
  }

  /** Presses one button of a card, whatever it does. */
  async choose(card, button) {
    if (!button || this.answering !== null) return;
    if (button.kind === "answer") return this.answer(card, button.answer, button);
    if (button.kind === "terminal") return this.answerTerminal(card, { option: button.option }, button);
    if (button.action === "reply") return this.type(card);
    if (button.action === "review") {
      this.confirming = null;
      this.mark(card, { ...button, busy: button.busy ?? "Opening\u2026" }, "busy");
      if (button.task) {
        const task = (this.state?.tasks ?? []).find((entry) => entry.id === button.task);
        // The Accept card is where a task is reviewed (the row's Review and the
        // task head's do the same); the tab this card sits in is already shown (ND22).
        openAccept({ task: button.task, title: task?.title ?? "", ...(task ? { snapshot: task } : {}) });
      }
      this.mark(card, button, "chose");
      return;
    }
    // Drop is the one button that asks twice: the first press arms it, the second drops.
    if (button.confirm && this.confirming !== card.id) {
      this.confirming = card.id;
      this.cx.notify();
      return;
    }
    this.confirming = null;
    if (button.action === "ask_assistant") return this.askAssistant(card, button);
    return this.act(card, button);
  }

  /** Answers one card; the service takes it exactly once. */
  async answer(card, text, button = null) {
    const body = answerBody(card, text, button?.ask ?? null);
    if (!body || this.answering !== null) return;
    this.answering = card.id;
    this.answerRefusal = null;
    if (!(this.client || (await ensureClient(this)))) {
      this.answering = null;
      this.answerRefusal = downNotice();
      this.cx.notify();
      return;
    }
    this.mark(card, button ?? { busy: "Sending\u2026", chose: String(text).trim() }, "busy");
    // The task resumes at once when that was its last question; a refusal puts it back.
    const remaining = (this.asks?.asks ?? []).filter((ask) => ask.task === body.task).length;
    const sent = await press(this, {
      kind: "ask.answer",
      tasks: [body.task],
      extra: { ask: body.ask, remaining },
      send: async () => {
        try {
          return await this.client.answerAsk(body.task, body.ask, body.answer);
        } catch (err) {
          if (err?.code === "no-user-key") this.keyMissing = true;
          throw err;
        }
      },
    });
    if (sent.ok) {
      this.typing = null;
      this.draft?.set_value?.("");
      this.answering = null;
      this.mark(card, button ?? { chose: body.answer }, "chose");
      await this.refresh();
      return;
    }
    if (sent.ignored) {
      // Another press on this task is still being sent: say so on the card, keep the
      // person's words, and never leave it looking as if the answer was taken.
      this.restore(card, ANSWER_BUSY);
      return;
    }
    this.restore(card, sent.reason);
  }

  /**
   * Answers the question the agent's terminal waits on: the service presses the
   * dialog's own keys, and the card closes. A refusal (the question was answered
   * in the terminal meanwhile, the host could not press) puts the card back with
   * the reason under it.
   */
  async answerTerminal(card, { answers = [] }, button = null) {
    if (this.answering !== null) return;
    // A question already answered is answered once: the keys go to the terminal
    // blindly, and a second press lands on whatever it shows by then (D12).
    if (card.question && this.answeredQ === card.question) return;
    this.answering = card.id;
    this.answerRefusal = null;
    if (!(this.client || (await ensureClient(this)))) {
      this.answering = null;
      this.answerRefusal = downNotice();
      this.cx.notify();
      return;
    }
    const last = (this.shown ?? []).filter((entry) => entry.from === "terminal" && entry.question === card.question).pop() ?? card;
    const said = answers.length === 1 ? (answers[0].text ?? (button?.label ?? String(answers[0].options?.[0] ?? ""))) : `${answers.length} answers`;
    this.mark(last, button ?? { busy: "Answering\u2026", chose: said }, "busy");
    try {
      await this.client.answerQuestion(this.space ?? COORDINATOR, card.question, { answers });
      this.answeredQ = card.question;
      this.answeredAt = Date.now();
      this.typing = null;
      this.draft?.set_value?.("");
      this.answering = null;
      this.held().delete(last.id);
      // The cards close now; the record catches up on the next read.
      this.chat = { ...this.chat, question: null };
      this.syncDialog();
      this.cx.notify();
      await this.refresh();
      this.releaseHeld(this.slot);
    } catch (err) {
      // The cards stay, with the reason in one line under the last.
      this.restore(last, reason(err));
    }
  }

  /**
   * Keeps the dialog's answers and the shared *asking* flag in step with the
   * question the chat holds: a dialog's boxes are made once, when its cards
   * first show, and the pane's *Needs you* mark is on only while they are.
   */
  syncDialog() {
    const dialog = this.chat?.question ?? null;
    const shown = dialog !== null && !this.answered(dialog.id);
    if (shown && this.dlg?.id !== dialog.id) {
      this.dlg = {
        id: dialog.id,
        picks: dialog.questions.map(() => []),
        inputs: dialog.questions.map(() => InputState.new({ placeholder: "Or type your own answer", value: "" })),
      };
    } else if (!shown) {
      this.dlg = null;
    }
    const space = this.space ?? COORDINATOR;
    const flags = shared(ASKING_KEY) ?? {};
    const next = withAsking(flags, space, shown);
    // Written only when it moves, or when the beat is due, so a quiet chat stays quiet.
    if (shown !== Boolean(flags[space]) || (shown && Date.now() - (flags[space] ?? 0) > 5000)) setShared(ASKING_KEY, next);
  }

  /** One option pressed: a pick-one card holds it (and drops its words), a pick-several card ticks or unticks it. */
  pick(card, option) {
    if (!this.dlg || this.dlg.id !== card.question || this.answering !== null) return;
    this.answerRefusal = null;
    const held = this.dlg.picks[card.index] ?? [];
    if (card.multi) {
      this.dlg.picks[card.index] = held.includes(option) ? held.filter((n) => n !== option) : [...held, option];
    } else {
      this.dlg.picks[card.index] = [option];
      this.dlg.inputs[card.index]?.set_value?.("");
      // A dialog of one pick-one question is answered by the press itself.
      if (card.lone) {
        this.sendDialog(card);
        return;
      }
    }
    this.cx.notify();
  }

  /** The dialog's answers as they stand: `answers` for the service and the `missing` questions. */
  dialogState(card) {
    const cards = (this.shown ?? []).filter((entry) => entry.from === "terminal" && entry.question === card.question);
    const texts = (this.dlg?.inputs ?? []).map((input) => input?.value?.() ?? "");
    return { cards, ...dialogAnswers(cards, this.dlg?.picks ?? [], texts) };
  }

  /** Sends every question's answer together, once each has one. */
  async sendDialog(card) {
    const { answers, missing } = this.dialogState(card);
    if (missing.length > 0) {
      this.answerRefusal = { card: card.id, text: `Answer ${missing.map((i) => `question ${i + 1}`).join(", ")} first, then send.` };
      this.cx.notify();
      return;
    }
    await this.answerTerminal(card, { answers });
  }

  /**
   * Sends the message that was held while a question waited, once none does: the
   * words are still in the composer, so it is the composer's own send.
   */
  releaseHeld(slot) {
    if (this.holdSend === null || this.holdSend !== slot || slot !== this.slot) return;
    if (this.chat?.question && !this.answered(this.chat.question.id)) return;
    // The service saw a question this chat's page did not: wait for the next read before trying again.
    if (Date.now() < (this.holdAfter ?? 0)) return;
    // The person changed the words since they were held (cleared the box, answered in the
    // terminal, began a new draft): that draft was never asked to be sent.
    if (this.input.value() !== (this.heldText ?? this.input.value())) {
      this.holdSend = null;
      this.heldText = null;
      return;
    }
    this.holdSend = null;
    this.heldText = null;
    this.refusal = null;
    if (this.input.value().trim() !== "" || (this.files ?? []).length > 0) this.send();
  }

  /** Runs one service action a card's button names. */
  async act(card, button = null) {
    const payload = button?.payload ?? card.action;
    if (!payload || this.answering !== null) return;
    // Override and Accept are the person's decision and go through the Accept popup:
    // the card opens it (an Accept is pressed there at once and goes straight through
    // with the user key, or the popup says to set the login password in Settings).
    if (needsUserKey(payload.kind) && payload.task) {
      openAccept({ task: payload.task, title: "", ...(payload.kind === "task.accept" ? { press: "task.accept" } : {}) });
      return;
    }
    this.answering = card.id;
    this.answerRefusal = null;
    if (!(this.client || (await ensureClient(this)))) {
      this.answering = null;
      this.answerRefusal = downNotice();
      this.cx.notify();
      return;
    }
    this.mark(card, button ?? { busy: "Running\u2026", chose: card.actionLabel ?? "Run" }, "busy");
    try {
      await this.client.action(payload);
      this.answering = null;
      this.mark(card, button ?? { chose: card.actionLabel ?? "Run" }, "chose");
      await this.refresh();
      return;
    } catch (err) {
      this.restore(card, reason(err));
    }
  }

  /** Hands a card to the coordinator in words, so it can say what to do. */
  async askAssistant(card, button) {
    const body = outgoing(COORDINATOR, `Help me decide: ${card.text}`);
    if (!body || this.answering !== null) return;
    this.answering = card.id;
    this.answerRefusal = null;
    if (!(this.client || (await ensureClient(this)))) {
      this.answering = null;
      this.answerRefusal = downNotice();
      this.cx.notify();
      return;
    }
    this.mark(card, button, "busy");
    try {
      await this.client.call("POST", "/api/chat", { body });
      this.answering = null;
      this.mark(card, button, "chose");
      await this.refresh();
    } catch (err) {
      this.restore(card, reason(err));
    }
  }

  /** Sends the words typed on a card: the answer of an ask, or a reply to the agent of a notice. */
  async respond(card, text) {
    if (card.from === "terminal") {
      this.dlg?.inputs?.[card.index]?.set_value?.(String(text));
      if (card.multi) this.dlg.picks[card.index] = [];
      return this.sendDialog(card);
    }
    if ((card.asks ?? []).length > 0 || card.ask) return this.answer(card, text);
    const body = outgoing(card.task || COORDINATOR, text);
    if (!body || this.answering !== null) return;
    const button = { busy: "Replying\u2026", chose: `Reply: ${String(text).trim()}` };
    this.answering = card.id;
    this.answerRefusal = null;
    if (!(this.client || (await ensureClient(this)))) {
      this.answering = null;
      this.answerRefusal = downNotice();
      this.cx.notify();
      return;
    }
    this.mark(card, button, "busy");
    try {
      await this.client.call("POST", "/api/chat", { body });
      this.typing = null;
      this.draft?.set_value?.("");
      this.answering = null;
      this.mark(card, button, "chose");
      await this.refresh();
    } catch (err) {
      this.restore(card, reason(err));
    }
  }

  /**
   * Reads again when the chat's answer is old, from the beat (never from a paint, D19).
   *
   * A block that is hidden in a stack (the thread's chat, while its terminal is
   * shown) is not guaranteed to keep the timer `init` started, so the beat of a
   * shown chat is also when a stale chat catches up. `loading` keeps one read in flight and the
   * floor keeps a repaint from becoming a poll.
   */
  revalidate() {
    // A read in flight, whoever started it, is the catch-up: a paint during the
    // timer's read used to queue a second one after it (D18).
    if (this.loading || this.__flight || Date.now() - this.loadedAt < FLOOR_MS) return;
    this.loading = true;
    this.refresh(this.cx, "floor").finally(() => {
      this.loading = false;
      this.loadedAt = Date.now();
    });
  }

  render() {
    const t = theme();
    const colors = tone(t);
    // What the person just pressed shows at once: the board with the pending actions
    // applied, and the questions they answered already gone (`tasks.optimistic`).
    const folder = this.client?.folder ?? activeFolder();
    const board = overlay(this.state, folder, readOps().ops);
    const gone = answeredAsks(folder);
    const open = this.asks ? { ...this.asks, asks: (this.asks.asks ?? []).filter((ask) => !gone.has(`${ask.task}/${ask.id}`)) } : this.asks;
    // The question the agent's terminal waits on is a card of this chat, at the
    // bottom; the one just answered stays away until the record says it is over.
    const asked = this.chat?.question && !this.answered(this.chat.question.id) ? questionCards(this.chat.question, this.space ?? COORDINATOR) : [];
    const live = [...cardsOf(board, open), ...asked];
    // A card the person just answered stays, saying what they chose, until the service stops listing it.
    const every = this.held().size === 0 ? live : [...cardsOf(board, this.asks), ...asked].filter((card) => this.held().has(card.id) || live.some((have) => have.id === card.id));
    for (const id of [...this.held().keys()]) if (!every.some((card) => card.id === id)) this.held().delete(id);
    const list = this.space === null ? [] : forSpace(every, this.space);
    this.shown = list;
    const rows = timeline(this.windowOf(withEchoes(this.chat, this.myEchoes())), list);
    this.shownRows = rows;
    this.handleSlot = 0;
    this.reveal(rows, list);
    const said =
      this.refusal ??
      this.failure ??
      errorLine(board) ??
      noticeLine(board) ??
      coordinatorDown(this.space, this.state) ??
      (rows.length === 0 ? status(this.chat) : null);
    return v_flex()
      .size_full()
      .bg(t.background)
      .on_size_change((size, cx) => {
        const w = size?.width ?? 0;
        if (Math.abs(w - this.width) > 1) {
          this.width = w;
          cx?.notify?.();
        }
      })
      .child(
        v_flex()
          .id("chat-rows")
          .flex_1()
          .min_h(0)
          .overflow_y_scrollbar()
          .track_scroll(this.scroll)
          .on_scroll_wheel((event) => this.wheel(event))
          .on_mouse_down("left", (event) => {
            // Only a press on the scrollbar strip (the list's right edge) is a grab; a
            // press on a row's control ("Show more", a collapse) never lets go.
            this.grabbedAt = onScrollbar(event) ? Date.now() : 0;
            this.pressedAt = Date.now();
            this.scrollSoon();
          })
          .on_mouse_up("left", () => {
            this.grabbedAt = 0;
            this.pressedAt = 0;
            this.scrollSoon();
          })
          .children(
            rows.length === 0
              ? [this.blank(t, said)]
              : [...rows.map((row) => this.row(t, colors, row)), div().h(10).flex_none()],
          ),
      )
      .when(this.space === COORDINATOR && Boolean(this.notice), (el) =>
        el.child(this.column(div().pb(4).text_size(TEXT.label).text_color(t.muted).child(this.notice))),
      )
      .when(said !== null && rows.length > 0, (el) =>
        el.child(
          this.column(
            h_flex()
              .pb(4)
              .gap(8)
              .items_center()
              .text_size(TEXT.label)
              .text_color(t.muted)
              .child(div().flex_1().min_w(0).child(said))
              .when(said === SEND_REFUSED, (row) => row.child(this.button(t, "Show terminal", () => this.showTerminal(), false)))
              .when(said !== null && said === this.refusal && this.refusalNeedsPassword === true, (row) =>
                row.child(panelButton(t, "model-settings", "Open Settings", { kind: "secondary", onClick: () => openSettings({ page: "remote", focus: "password" }) })),
              ),
          ),
        ),
      )
      .when((this.fileError ?? null) !== null, (el) =>
        el.child(this.column(div().pb(4).text_size(TEXT.label).text_color(colors.red).child(this.fileError))),
      )
      .when(this.working(), (el) => el.child(this.workingLine(t)))
      .child(this.composer(t, colors));
  }

  /** The shown card's button of that name, pressed the way a click presses it (the `button` command; live checks). */
  pressLabel(label) {
    for (const card of this.shown ?? []) {
      const button = card.buttons.find((b) => b.label === label);
      if (button) return this.choose(card, button);
    }
    return null;
  }

  /** Presses the terminal question's n-th button, or answers it with `words` (the `choose` and `reply` commands). */
  pressShown(n, words = null) {
    const card = (this.shown ?? []).find((c) => c.from === "terminal");
    if (!card) return;
    if (words !== null) this.respond(card, words);
    else if (card.options[n - 1]) this.pick(card, n);
  }

  /**
   * Whether this terminal question was just answered and its card is still
   * hidden while the record catches up.
   *
   * Only within the grace. After it the record still listing the same question
   * is a slow program, not a press that did not take, so its card is drawn —
   * disabled, by [`answeredQ`] — and never answered twice (D12).
   */
  answered(id) {
    if (id !== this.answeredQ) return false;
    return Date.now() - this.answeredAt < ANSWER_GRACE_MS;
  }

  /** Shows the agent's terminal: the thread's Terminal view, or this pane's terminal. */
  showTerminal() {
    if (this.thread) {
      openThread({ task: this.space, title: "" }, "terminal");
      return;
    }
    // A task's tab switches to its live agent's terminal like the coordinator's (the pane's
    // header takes the request); only a task with no running agent has nothing for the switch
    // to show, and its terminal view is in the Tasks thread.
    if (this.fixed && this.fixed !== COORDINATOR && !props()?.terminal && taskTerminal(this.fixed, terminals()) === null) {
      openThread({ task: this.fixed, title: "" }, "terminal");
      return;
    }
    setShared(TERMINAL_KEY, { space: this.space ?? COORDINATOR, at: Date.now() });
  }

  /** A request that a task's tab opened by a click takes the keyboard: the composer is focused. */
  takeComposer() {
    const want = shared(COMPOSER_KEY);
    if (!want || want.at === this.composerSeen) return;
    this.composerSeen = want.at;
    if (this.fixed && want.space === this.fixed) {
      // Consumed once: a request that is read is cleared, so no start replays it.
      setShared(COMPOSER_KEY, null);
      if (Date.now() - want.at < 10_000) this.input.focus();
    }
  }

  /** A request from the pane's Needs you pill to show this chat's card: the next reveal lands on it. */
  focusCard() {
    const want = shared(FOCUS_KEY);
    if (!want || want.at === this.focusSeen) return;
    this.focusSeen = want.at;
    if (want.space === (this.space ?? COORDINATOR)) setShared(FOCUS_KEY, null);
    if (want.space === (this.space ?? COORDINATOR) && Date.now() - want.at < 10_000) {
      this.pinned = "card";
      this.litUntil = Date.now() + LIT_MS;
      this.cx.spawn?.(async () => {
        await this.cx.sleep(LIT_MS + 50);
        this.cx.notify();
      });
    }
  }

  /**
   * Scrolls to what the person came for. A new task opens on its first waiting
   * card (the "needs you" row and the toast land there), anything else on the
   * newest row; a card that arrived while it was shown is looked at too.
   */
  reveal(rows, list) {
    const cards = list.length;
    this.firstKey = rows.find((row) => row.kind !== "older" && row.kind !== "top")?.key ?? null;
    // Rows drawn above (a window grown, an older page) keep the row that was first
    // where it was; rows at the end are followed only from the bottom.
    if (this.hold !== null) {
      const at = rows.findIndex((row) => row.key === this.hold);
      this.hold = null;
      if (at > 0) {
        this.scroll.scroll_to_item(at);
        this.settleUntil = Date.now() + SETTLE_MS;
      }
      this.drawn = { rows: rows.length, cards, tail: tailOf(rows) };
      return;
    }
    const tail = tailOf(rows);
    const moved = tailMoved(this.drawn.tail ?? null, tail);
    const grew = (moved !== null && this.following && this.drawn.rows > 0) || cards > this.drawn.cards;
    if (!grew && this.pinned === null) {
      this.drawn = { rows: rows.length, cards, tail };
      return;
    }
    if (rows.length > 0 && (grew || this.pinned !== null)) {
      this.scrollSoon();
      const card = firstCard(rows);
      // The newest is the spacer after the last row, so a tall last reply shows its end.
      const at = (this.pinned === "card" || cards > this.drawn.cards) && card !== -1 ? card : rows.length;
      this.scroll.scroll_to_item(at);
      // A scroll to a card is somewhere other than the end: the person is now looking at it, so
      // the re-pin in `watchScroll` must not undo it. Reaching the bottom follows again.
      if (at !== rows.length) this.following = false;
      if (this.pinned === "card") this.settleUntil = Date.now() + SETTLE_MS;
      // A "card" request waits for the rows it names; the rest are spent now.
      if (this.pinned !== "card" || card !== -1 || this.chat.messages.length > 0) this.pinned = null;
    }
    this.drawn = { rows: rows.length, cards, tail };
  }

  /**
   * The messages drawn: the newest `win`, or from the same top message when the
   * person is scrolled up (new ones arriving at the end do not move it). Back at the
   * bottom the window is the newest rows again.
   */
  windowOf(chat) {
    const messages = chat?.messages ?? [];
    this.win = this.following ? shrinkWindow(messages.length) : anchorWindow(messages, this.topMsg, this.win);
    this.topMsg = messages[messages.length - this.win] ?? null;
    return windowed(chat, this.win);
  }

  /**
   * The person's wheel or trackpad over the rows (gpui: a positive `delta.y` moves the
   * content down, so the view goes up). Up lets go of the bottom; down changes nothing
   * here, `watchScroll` follows again once the person reaches the bottom.
   */
  wheel(event) {
    this.scrollSoon();
    // A wheel means no button is held on the scrollbar: a grab whose release never reached
    // the list (let go outside it) is over.
    this.grabbedAt = 0;
    this.pressedAt = 0;
    if ((event?.delta?.y ?? 0) <= 0) return;
    this.following = false;
    this.letGoUntil = Date.now() + LET_GO_MS;
  }

  /** Starts (or extends) a short burst of quick scroll looks after a scroll event or a draw. */
  scrollSoon() {
    this.burstUntil = Date.now() + SCROLL_BURST_MS;
    if (this.bursting || !this.cx?.timer?.after) return;
    this.bursting = true;
    const step = () => {
      this.watchScroll();
      if (Date.now() < this.burstUntil) this.cx.timer.after(SCROLL_SOON_MS, step);
      else this.bursting = false;
    };
    this.cx.timer.after(SCROLL_SOON_MS, step);
  }

  /**
   * Looks at where the person has scrolled to. Near the top, the next window is
   * drawn above (and, once the window holds every message, the older page is
   * read); back at the bottom the newest rows are drawn again and what was loaded
   * beyond `KEEP` goes.
   */
  watchScroll() {
    const rows = this.scroll?.offset ? this.scroll : null;
    if (rows === null || this.pinned !== null || Date.now() < this.settleUntil) return;
    const y = rows.offset().y;
    const view = rows.viewport_size().height;
    const content = rows.content_size().height;
    const bottom = atBottom({ y, view, content });
    // SHP-303: following lets go only on the person's own input (`wheel`, a press on
    // the scrollbar), never on what the offsets look like. Every other reading that is
    // not the bottom is layout (a row laid out taller, a footer that changed height, a
    // collapse clamping the offset): a following chat scrolls to its end again.
    let grabbing = this.grabbedAt !== 0 && Date.now() - this.grabbedAt < GRAB_MS;
    // A press that is not on the strip (a synthetic drag may not report its position) and then
    // moves the offset UP with the content and the view unchanged is a drag, not layout: layout
    // changes the content or the view height. A row control's press changes neither offset nor size.
    const prev = this.lastRead;
    this.lastRead = { y, view, content };
    if (!grabbing && this.pressedAt !== 0 && Date.now() - this.pressedAt < GRAB_MS && prev && y < prev.y - 1 && content === prev.content && view === prev.view) {
      grabbing = true;
    }
    if (this.following && !bottom && grabbing) this.following = false;
    if (this.following && !bottom) {
      this.pinned = "bottom";
      this.cx.notify();
      return;
    }
    // Everything fits in the pane and there is more before it: no scroll will ask for it.
    const mayRead = !this.loadingOlder && Date.now() >= (this.olderRetryAt ?? 0);
    if (bottom && content <= view && this.win >= (this.chat?.messages?.length ?? 0) && this.chat?.older && mayRead) {
      void this.loadOlder();
      return;
    }
    // A stale grab (a release outside the list never reaches on_mouse_up) must not block this:
    // at the bottom, following is right even mid-drag; a drag up lets go on the next read.
    if (bottom && !this.following && Date.now() >= this.letGoUntil) {
      this.following = true;
      const before = this.chat;
      this.chat = settle(this.chat);
      this.pinned = "bottom";
      if (this.chat !== before) this.refresh(this.cx, "floor");
      this.cx.notify();
      return;
    }
    if (bottom || this.following) return;
    if (y >= NEAR_TOP) return;
    const held = this.chat?.messages?.length ?? 0;
    if (this.win < held) {
      this.hold = this.firstKey ?? null;
      this.win = growWindow(this.win, held, WINDOW_STEP);
      this.ensureHandles(this.win);
      this.topMsg = null;
      this.cx.notify();
    } else if (this.chat?.older && mayRead) {
      void this.loadOlder();
    }
  }

  /**
   * One row's place: the pane's full width, `GUTTER` px in from each edge (as
   * Shepherdr's 36). Every row, card and the composer sit in it, so the edges line
   * up at every pane width.
   */
  column(el) {
    return h_flex()
      .w_full()
      .flex_none()
      .justify_center()
      .child(div().w_full().px(GUTTER).child(el));
  }

  /** What an empty timeline says, in the panel and not in a tooltip. */
  blank(t, said) {
    // "Loading…" is for the first moments of a conversation never read: once the
    // read has failed, or taken longer than LOADING_MS, the chat is the empty one
    // (or says why), never a spinner for ever.
    if (this.loaded && !this.loaded.has(this.slot) && this.failure === null) {
      if (Date.now() - this.slotSince < LOADING_MS) {
        // Repaint when the wait is over, whatever the read did.
        if (this.timed !== this.slotSince) {
          this.timed = this.slotSince;
          this.cx.spawn(async () => {
            await this.cx.sleep(LOADING_MS);
            this.cx.notify();
          });
        }
        return v_flex().w_full().flex_1().px(24).py(32).items_center().child(div().text_size(TEXT.label).text_color(t.muted).child("Loading…"));
      }
    }
    return v_flex()
      .w_full()
      .flex_1()
      .px(24)
      .py(32)
      .gap(6)
      .items_center()
      .child(div().text_size(TEXT.body).font_medium().text_color(t.foreground).child(WORDS.emptyTitle))
      .child(div().text_size(TEXT.label).text_color(t.muted).child(said ?? emptyWords(this.space, this.space === null && this.lostTab())))
      .when(said === SEND_REFUSED, (el) => el.child(this.button(t, "Show terminal", () => this.showTerminal(), false)))
      // No coordinator: the chat says so and offers to open the one that runs (its tab was
      // closed) or start one — never another agent's conversation in its place.
      .when(said === WORDS.coordinatorDown, (el) =>
        el.child(this.button(t, "Open coordinator chat", () => this.openCoordinator(), true)),
      );
  }

  /** Reattaches the running coordinator, or starts one (`POST /api/coordinator/open`). */
  openCoordinator() {
    this.cx.spawn(async () => {
      try {
        const next = await attach(this.client, { wait: (ms) => this.cx.sleep(ms) });
        await next.client?.openCoordinator();
      } catch (err) {
        this.failure = reason(err);
      }
      this.cx.notify();
    });
  }

  /** One row of the timeline. */
  row(t, colors, row) {
    if (row.kind === "top") {
      return div()
        .w_full()
        .flex_none()
        .py(8)
        .flex()
        .justify_center()
        .text_size(TEXT.label)
        .text_color(t.dim)
        .child(WORDS.top);
    }
    if (row.kind === "older") {
      return div()
        .w_full()
        .flex_none()
        .py(8)
        .flex()
        .justify_center()
        .text_size(TEXT.label)
        .text_color(t.muted)
        // While a page is being read it is a quiet line, not a button.
        .when(this.loadingOlder !== true, (el) => el.cursor_pointer().on_click(clickPress(() => void this.loadOlder())))
        .child(this.loadingOlder === true ? WORDS.loadingOlder : WORDS.older);
    }
    if (row.kind === "card") return this.card(t, colors, row.card);
    if (row.kind === "tools") return this.tools(t, row);
    return this.message(t, row);
  }

  /**
   * A message's words: markdown for the prose, and each fenced code block (or line
   * that is only one command) drawn as its own row with a copy icon at the top
   * right, beside the code and never over it.
   */
  body(t, key, message, text) {
    const parts = segments(text);
    if (parts.every((part) => part.kind === "prose")) {
      return TextView.markdown(`chat-md-${key}`, markdownOf(message, text) || " ")
        .selectable(true)
        .on_link_click((url) => this.link(url));
    }
    return v_flex()
      .w_full()
      .min_w(0)
      .gap(6)
      .children(
        parts.map((part, i) => {
          const id = `chat-md-${key}-${i}`;
          if (part.kind === "prose") {
            return TextView.markdown(id, markdownOf(message, part.text) || " ")
              .selectable(true)
              .on_link_click((url) => this.link(url));
          }
          const done = this.copiedCode === id;
          return h_flex()
            .w_full()
            .min_w(0)
            .gap(4)
            .items_start()
            .child(div().flex_1().min_w(0).child(TextView.markdown(id, part.text).selectable(true)))
            .child(
              iconButton(t, `chat-copy-${key}-${i}`, done ? "check" : "copy", "Copy", {
                size: 22,
                onClick: (_event, cx) => this.copyCode(id, part.copy, cx),
              }),
            );
        }),
      );
  }

  /** Puts a code block's text on the clipboard; its icon is a check for 2 s. */
  copyCode(id, text, cx = this.cx) {
    cx?.write_to_clipboard?.(text);
    this.copiedCode = id;
    this.copiedTimer?.cancel?.();
    this.copiedTimer =
      this.cx?.timer?.after?.(COPIED_MS, () => {
        this.copiedCode = null;
        this.cx?.notify?.();
      }) ?? null;
    this.cx?.notify?.();
  }

  /**
   * One message: the agent's at the left, the person's at the right.
   *
   * A tool call is a dim mono line under the reply that ran it rather than a
   * bubble of its own (Shepherdr's rule); a long reply folds under a "Show more".
   */
  message(t, row) {
    const message = row.message;
    const open = this.opened.has(row.key);
    // A reply opens with its quote: drawn compactly above the words, never echoed in them.
    const split = mine(message) ? splitQuote(message.text) : { quote: null, body: message.text };
    const shown = folding(split.body, open);
    const parts = [];
    const attached = message.attachments ?? [];
    if (message.text.trim() !== "" || attached.length > 0) {
      parts.push(
        div()
          .px(12)
          .py(8)
          .min_w(0)
          .rounded(RADIUS.bubble)
          .text_size(TEXT.body)
          .text_color(t.foreground)
          // The agent's words sit in a raised bubble; the person's are an accent
          // tint, which is how a long column of one voice stays readable.
          .when(!mine(message) && message.role !== "news", (el) => el.bg(t.raised))
          // What the service told the agent is a quiet news line, not a bubble.
          .when(message.role === "news", (el) => el.px(4).py(2).text_color(t.muted).text_size(TEXT.label))
          .when(mine(message), (el) => el.bg(t.accent + "33").border_1().border_color(t.accent + "4d"))
          .when(split.quote !== null, (el) => el.child(this.quoted(t, row.key, split.quote)))
          .when(split.body.trim() !== "", (el) =>
            el.child(this.body(t, row.key + (open ? "" : shown.folded ? "-f" : ""), message, shown.text)),
          )
          .when(attached.length > 0, (el) => el.child(this.sentFiles(t, row.key, attached, message.text.trim() !== ""))),
      );
    }
    if (shown.foldable) {
      parts.push(
        div()
          .id(`chat-fold-${row.key}`)
          .px(4)
          .text_size(TEXT.label)
          .text_color(t.muted)
          .cursor_pointer()
          .hover((s) => s.text_color(t.foreground))
          .on_click(() => this.toggle(row.key))
          .child(open ? WORDS.showLess : WORDS.showMore),
      );
    }
    if (parts.length === 0) return div();
    const slot = this.handleSlot++;
    const rowFocus = this.handles.get(slot, 0);
    const replyFocus = this.handles.get(slot, 1);
    const shown_ = this.hoverKey === row.key || rowFocus?.is_focused?.(this.cx) === true || replyFocus?.is_focused?.(this.cx) === true;
    const reply = message.role !== "news" && shown_ ? this.replyButton(t, row, replyFocus) : null;
    return this.column(
      h_flex()
      .id(`chat-row-${row.key}`)
      .when(rowFocus !== null, (el) => el.track_focus(rowFocus))
      .w_full()
      .py(5)
      .gap(6)
      .items_center()
      .justify_end()
      .when(!mine(message), (el) => el.justify_start())
      .on_hover((over, own) => {
        this.ensureHandles(this.win);
        const next = over ? row.key : this.hoverKey === row.key ? null : this.hoverKey;
        if (next === this.hoverKey) return;
        this.hoverKey = next;
        (own ?? this.cx)?.notify?.();
      })
      .when(mine(message) && reply !== null, (el) => el.child(reply))
      .child(
        v_flex()
          // A definite width: sized by its content alone, a short message collapsed to one
          // letter per row (see `bubbleSpan`).
          .w(bubbleSpan([shown.text, split.quote ? `${split.quote.author} ${split.quote.excerpt}` : "", ...attached.map((file) => `    ${file.name}`)].join("\n"), this.width, mine(message)))
          .min_w(0)
          .gap(3)
          .children(parts)
          .when(message.at_ms !== null, (el) =>
            el.child(
              div()
                .w_full()
                .flex()
                .px(4)
                .when(mine(message), (inner) => inner.justify_end())
                .text_size(TEXT.id)
                .text_color(t.dim)
                .child(when(message.at_ms) || ""),
            ),
          ),
      )
      .when(!mine(message) && reply !== null, (el) => el.child(reply)),
    );
  }

  /** The Reply action beside a bubble, shown while the pointer is over its row. */
  replyButton(t, row, handle) {
    return h_flex()
      .id(`chat-reply-${row.key}`)
      .h(22)
      .px(8)
      .gap(4)
      .flex_none()
      .items_center()
      .rounded(RADIUS.control)
      .text_size(TEXT.label)
      .text_color(t.muted)
      .cursor_pointer()
      .hover((s) => s.bg(t.hover).text_color(t.foreground))
      .when(handle !== null, (el) => el.track_focus(handle))
      .tooltip(REPLY_LABEL)
      .on_key_down((e, cx) => {
        const key = String(e?.key ?? "").toLowerCase();
        if (key !== "enter" && key !== " " && key !== "space") return;
        cx.stop_propagation();
        this.reply(row);
      })
      .on_click(clickPress(() => this.reply(row)))
      .child("↩ Reply");
  }

  /** Grows the focus-handle pool to `count` rows. Only init and event handlers call it (see lib/focuspool.js). */
  ensureHandles(count) {
    this.handles.ensure(count);
  }

  /** Sizes the pool for every held row, capped. Called wherever the held messages change, never from render. */
  syncHandles() {
    if (!this.handles) return;
    this.handles.sync(this.win ?? WINDOW, this.chat?.messages?.length ?? 0);
  }

  /**
   * The quote a sent reply carries, compact above the person's words: the author
   * on a line of its own, then the quoted words as plain text clipped to two whole
   * lines (ending in an ellipsis), with the accent bar along the whole quote.
   */
  quoted(t, key, quote) {
    const lines = clipLines(quote.excerpt, this.quoteChars(46), 2);
    return h_flex()
      .id(`chat-quoted-${key}`)
      .w_full()
      .min_w(0)
      .mb(6)
      .gap(6)
      .text_size(TEXT.label)
      .text_color(t.muted)
      .child(div().w(3).h(quoteHeight(quote.author !== "", lines.length)).flex_none().rounded(2).bg(t.accent))
      .child(
        v_flex()
          .flex_1()
          .min_w(0)
          .when(quote.author !== "", (el) => el.child(div().truncate().font_medium().text_color(t.foreground).child(quote.author)))
          .children(lines.map((line) => div().whitespace_nowrap().truncate().child(line))),
      );
  }

  /** How many label-size characters fit on a line of a quote, `pad` px of the pane being taken by the rest. */
  quoteChars(pad) {
    return Math.max(12, Math.floor((Math.min(Number(this.width) || 560, 560) - 2 * GUTTER - 24 - pad) / 6.5));
  }

  /** The files a sent message carried, as chips inside its bubble: a name that opens the file on a click. */
  sentFiles(t, key, attached, below) {
    return h_flex()
      .w_full()
      .min_w(0)
      .gap(6)
      .flex_wrap()
      .when(below, (el) => el.pt(6))
      .children(
        attached.map((file, index) =>
          h_flex()
            .id(`chat-sent-${key}-${index}`)
            .h(24)
            .max_w(220)
            .px(8)
            .gap(5)
            .items_center()
            .rounded(RADIUS.control)
            .bg(t.raised)
            .text_size(TEXT.label)
            .text_color(t.foreground)
            .cursor_pointer()
            .hover((s) => s.bg(t.hover))
            .on_click(clickPress(() => this.openFile(file.path)))
            .child(svg(iconFile(files.isImage(file.path) ? "files" : "file-text")).size(12).flex_none().text_color(t.dim))
            .child(div().min_w(0).truncate().child(file.name)),
        ),
      );
  }

  /** Opens an attached file with the system's own program for it. */
  openFile(path) {
    if (typeof path !== "string" || !path.startsWith("/")) return;
    exec("open", [path]).catch(() => exec("xdg-open", [path]).catch(() => {}));
  }

  /**
   * A run of tool calls as one folded row (Shepherdr's "tools" row): "Ran a
   * command", "Read a file, ran 2 commands", opening to each call on a click.
   */
  tools(t, row) {
    const open = this.opened.has(row.key);
    return this.column(
      v_flex()
      .id(`chat-tools-${row.key}`)
      .w_full()
      .py(3)
      .child(
        v_flex()
          .min_w(0)
          .px(4)
          .gap(3)
          .child(
            h_flex()
              .gap(6)
              .items_center()
              .cursor_pointer()
              .text_size(TEXT.label)
              .text_color(t.dim)
              .hover((s) => s.text_color(t.foreground))
              .on_click(() => this.toggle(row.key))
              .child(div().flex_none().w(10).child(open ? "⌄" : "›"))
              .child(div().flex_1().min_w(0).truncate().child(toolsSummary(row.calls))),
          )
          .when(open, (el) =>
            el.child(
              v_flex()
                .pl(16)
                .gap(2)
                .children(
                  row.calls.map((call) =>
                    div()
                      .text_size(TEXT.id)
                      .font_family("JetBrains Mono")
                      .text_color(t.muted)
                      .truncate()
                      .child(toolLine(call)),
                  ),
                ),
            ),
          ),
      ),
    );
  }

  /**
   * One waiting card, in the timeline (Shepherdr's `chat/cards.js`): what the agent
   * asks, the choices as buttons, and a box for words where the card takes them.
   * An escalation is the engine's, with the verb a person still has to run.
   */
  card(t, colors, card_) {
    const tone_ = card_.notice ? t.muted : colors.amber;
    const refused = this.answerRefusal?.card === card_.id;
    // A terminal question this pane already answered is shown, disabled, until
    // the record catches up: a second press would type its keys blind (D12).
    const sent = Boolean(card_.question) && this.answeredQ === card_.question;
    const busy = this.answering === card_.id || sent;
    const pressed = this.pressOf(card_.id);
    const buttons = card_.buttons ?? [];
    const line = footer(card_);
    const lit = Date.now() < this.litUntil;
    return this.column(
      div()
      .w_full()
      .py(5)
      .child(
        v_flex()
          .id(`chat-card-${card_.id}`)
          .p(10)
          .gap(6)
          .rounded(RADIUS.card)
          .border_1()
          .border_color(refused ? colors.red : lit ? t.foreground : card_.notice ? t.border : tone_)
          .bg(lit ? t.selected ?? t.raised : t.raised)
          .child(
            div()
              .text_size(TEXT.id)
              .font_medium()
              .text_color(tone_)
              .child(card_.from === "terminal" && card_.total > 1 ? `${card_.title} \u00b7 ${card_.index + 1} of ${card_.total}${card_.multi ? " \u00b7 pick several" : ""}` : card_.from === "terminal" && card_.multi ? `${card_.title} \u00b7 pick several` : card_.title),
          )
          .child(div().text_size(TEXT.body).text_color(t.foreground).child(card_.text))
          .when(sent, (el) => el.child(div().text_size(TEXT.label).text_color(t.dim).child(ANSWER_WAITING)))
          .when(!sent && card_.from === "terminal" && !(card_.last && pressed !== null), (el) => el.child(this.dialogBody(t, colors, card_, busy)))
          .when(card_.verb !== null, (el) =>
            el.child(
              div()
                .min_w(0)
                .font_family("JetBrains Mono")
                .text_size(TEXT.id)
                .text_color(colors.amber)
                .child(card_.verb),
            ),
          )
          .when(line !== "" && pressed === null, (el) => el.child(div().text_size(TEXT.label).text_color(t.dim).child(line)))
          .when(pressed !== null, (el) =>
            el.child(
              div()
                .text_size(TEXT.label)
                .text_color(pressed?.phase === "chose" ? t.foreground : t.dim)
                .child(pressed?.phase === "chose" ? `You chose: ${pressed.label}` : pressed?.busy ?? ""),
            ),
          )
          .when(!sent && pressed === null && buttons.length > 0, (el) =>
            el.child(
              h_flex()
                .gap(6)
                .flex_wrap()
                .children(
                  buttons.map((button) =>
                    this.button(
                      t,
                      button.confirm && this.confirming === card_.id ? "Drop it" : button.label,
                      () => this.choose(card_, button),
                      busy,
                    ),
                  ),
                ),
            ),
          )
          .when(!sent && pressed === null && card_.freeText, (el) =>
            el.child(this.typeRow(t, card_, busy)),
          )
          .when(!sent && pressed === null && !card_.freeText && this.typing === card_.id, (el) =>
            el.child(this.typeRow(t, card_, busy)),
          )
          .when(refused, (el) =>
            el.child(div().text_size(TEXT.label).text_color(colors.red).child(this.answerRefusal.text)),
          )
          .when(refused && this.answerRefusal.settings === true, (el) =>
            el.child(
              panelButton(t, "answer-settings", "Open Settings", {
                kind: "secondary",
                onClick: () => openSettings({ page: "remote", focus: "password" }),
              }),
            ),
          ),
      ),
    );
  }

  /**
   * The body of one question card of a dialog: its options (a checkbox each when
   * the question takes several, a radio when one), each with what it means and
   * its preview, the box for the person's own words, and, on the last card, the
   * row that sends every answer together.
   */
  dialogBody(t, colors, card_, busy) {
    const picks = this.dlg?.id === card_.question ? (this.dlg.picks[card_.index] ?? []) : [];
    const input = this.dlg?.id === card_.question ? this.dlg.inputs[card_.index] : null;
    const state = card_.last ? this.dialogState(card_) : null;
    const total = state?.cards.length ?? 0;
    const done = total - (state?.missing.length ?? 0);
    return v_flex()
      .gap(6)
      .child(
        v_flex()
          .gap(4)
          .children(
            (card_.options ?? []).map((option) => {
              const on = picks.includes(option.answer);
              const glyph = card_.multi ? (on ? "\u2611" : "\u2610") : on ? "\u25cf" : "\u25cb";
              return v_flex()
                .id(`chat-pick-${card_.id}-${option.answer}`)
                .gap(2)
                .px(6)
                .py(4)
                .rounded(RADIUS.control)
                .border_1()
                .border_color(on ? t.accent : t.border)
                .when(!busy, (el) => el.cursor_pointer().hover((style) => style.bg(t.hover)).on_click(clickPress(() => this.pick(card_, option.answer))))
                .child(
                  h_flex()
                    .gap(6)
                    .items_start()
                    .child(div().flex_none().text_size(TEXT.body).text_color(on ? t.accent : t.muted).child(glyph))
                    .child(div().text_size(TEXT.body).font_medium().text_color(t.foreground).child(option.label)),
                )
                .when(option.description !== "", (inner) => inner.child(div().pl(20).text_size(TEXT.label).text_color(t.muted).child(option.description)))
                .when(option.preview !== "", (inner) =>
                  inner.child(
                    div().pl(20).child(
                      div()
                        .p(6)
                        .rounded(RADIUS.control)
                        .bg(t.background)
                        .font_family("JetBrains Mono")
                        .text_size(TEXT.label)
                        .text_color(t.foreground)
                        .child(option.preview),
                    ),
                  ),
                );
            }),
          ),
      )
      .when(input !== null, (el) => el.child(div().w_full().child(Input.new(input))))
      .when(card_.last, (el) =>
        el.child(
          h_flex()
            .gap(8)
            .items_center()
            .child(this.button(t, total > 1 ? `Send answers (${done} of ${total})` : "Send answer", () => this.sendDialog(card_), busy || done < total))
            .when(done < total, (row) => row.child(div().text_size(TEXT.label).text_color(t.dim).child("Answer every question to send."))),
        ),
      );
  }

  /** The words a card takes: a button that opens the box, then the box with Send and Cancel. */
  typeRow(t, card_, busy) {
    return this.typing === card_.id
      ? h_flex()
          .gap(6)
          .items_center()
          .child(div().flex_1().min_w(0).child(Input.new(this.draft)))
          .child(this.button(t, "Send", () => this.respond(card_, this.draft?.value?.() ?? ""), busy))
          .child(this.button(t, "Cancel", () => this.type(card_), false))
      : this.button(t, "Type an answer", () => this.type(card_), busy);
  }

  /** One small text button: the card's only act. */
  button(t, word, onClick, busy) {
    return h_flex()
      .h(24)
      .flex_none()
      .px(8)
      .items_center()
      .rounded(RADIUS.control)
      .border_1()
      .border_color(t.input ?? t.border)
      .text_size(TEXT.label)
      .text_color(busy ? t.dim : t.foreground)
      .when(!busy, (el) => el.cursor_pointer().hover((style) => style.bg(t.hover)).on_click(() => onClick()))
      .child(word);
  }

  /** "Working · Esc to stop", with a Stop button, above the box while the agent works. */
  workingLine(t) {
    return this.column(
      h_flex()
        .h(28)
        .gap(8)
        .items_center()
        .child(div().size(6).flex_none().rounded(3).bg(t.accent))
        .child(div().text_size(TEXT.label).text_color(t.muted).child("Working"))
        .child(div().flex_1())
        .child(
          h_flex()
            .id("chat-stop")
            .h(24)
            .px(8)
            .gap(5)
            .flex_none()
            .items_center()
            .rounded(RADIUS.control)
            .border_1()
            .border_color(t.input ?? t.border)
            .text_size(TEXT.label)
            .text_color(this.stopping ? t.dim : t.foreground)
            .cursor_pointer()
            .hover((s) => s.bg(t.hover))
            .on_click(clickPress(() => this.stop()))
            .child(svg(iconFile("stop-fill")).size(10).flex_none())
            .child("Stop")
            .child(div().text_color(t.dim).child("Esc")),
        ),
    );
  }

  /**
   * One round, 28 px button of the composer's bottom row (Shepherdr's shape: Send, the +,
   * the mic never change size, only their icon and fill). A press takes the click for
   * itself, so no ancestor's handler runs on it.
   */
  round(t, id, icon, fill, fn) {
    const el = div()
      .id(id)
      .size(ROUND)
      .flex_none()
      .flex()
      .items_center()
      .justify_center()
      .rounded(ROUND / 2)
      .when(fill === "solid", (e) => e.bg(t.solid ?? t.foreground).text_color(t.solid_foreground ?? t.background))
      .when(fill === "off", (e) => e.bg(t.raised).text_color(t.dim))
      .when(fill === "rec", (e) => e.bg(t.blocked ? `${t.blocked}22` : t.raised).text_color(t.blocked ?? t.foreground))
      .when(fill === "ghost", (e) => e.text_color(t.dim).hover((s) => s.bg(t.hover).text_color(t.foreground)))
      .child(svg(iconFile(icon)).size(14).flex_none());
    if (!fn) return el;
    return el.cursor_pointer().on_click(clickPress(fn));
  }

  /** The strip above the words: who wrote the message being replied to and an excerpt; a click shows it, × cancels. */
  quoteStrip(t) {
    if (!this.quote) return null;
    const quoteLines = clipLines(this.quote.excerpt, this.quoteChars(60), 2);
    return h_flex()
      .id("chat-quote")
      .w_full()
      .mx(10)
      .mt(8)
      .px(8)
      .py(4)
      .gap(8)
      .items_center()
      .rounded(RADIUS.control)
      .bg(t.raised)
      .text_size(TEXT.label)
      .child(div().w(3).h(quoteHeight(true, quoteLines.length)).flex_none().rounded(2).bg(t.accent))
      .child(
        v_flex()
          .id("chat-quote-body")
          .flex_1()
          .min_w(0)
          .cursor_pointer()
          .on_click(clickPress(() => this.showQuoted()))
          .child(div().truncate().font_medium().text_color(t.foreground).child(this.quote.author))
          .children(quoteLines.map((line) => div().whitespace_nowrap().truncate().text_color(t.muted).child(line))),
      )
      .child(
        div()
          .id("chat-quote-x")
          .size(16)
          .flex_none()
          .flex()
          .items_center()
          .justify_center()
          .rounded(8)
          .text_color(t.dim)
          .cursor_pointer()
          .hover((s) => s.bg(t.hover).text_color(t.foreground))
          .on_click(clickPress(() => this.cancelQuote()))
          .child(svg(iconFile("x")).size(10).flex_none()),
      );
  }

  /** The attached files, as chips above the words: a name and a × to take it off. */
  tiles(t) {
    if ((this.files ?? []).length === 0) return null;
    return h_flex()
      .w_full()
      .px(10)
      .pt(8)
      .gap(6)
      .flex_wrap()
      .children(
        this.files.map((file, index) =>
          h_flex()
            .id(`chat-file-${index}`)
            .h(24)
            .max_w(220)
            .pl(8)
            .pr(4)
            .gap(5)
            .items_center()
            .rounded(RADIUS.control)
            .bg(t.raised)
            .text_size(TEXT.label)
            .text_color(t.foreground)
            .child(svg(iconFile(file.image ? "files" : "file-text")).size(12).flex_none().text_color(t.dim))
            .child(div().min_w(0).truncate().child(file.name))
            .child(
              div()
                .id(`chat-file-x-${index}`)
                .size(16)
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(8)
                .text_color(t.dim)
                .cursor_pointer()
                .hover((s) => s.bg(t.hover).text_color(t.foreground))
                .on_click(clickPress(() => this.removeFile(index)))
                .child(svg(iconFile("x")).size(10).flex_none()),
            ),
        ),
      );
  }

  /** The row under the words while recording: cancel, the level, how long, done. */
  recordingRow(t) {
    const writing = this.dict.state === "writing";
    const secs = Math.max(0, Math.floor((Date.now() - this.dict.n) / 1000));
    const bar = (i) => div().w(3).h(3 + Math.round(Math.min(1, this.level * (0.5 + (i % 3) * 0.25)) * 18)).flex_none().rounded(2).bg(t.foreground);
    return h_flex()
      .h(36)
      .pl(6)
      .pr(6)
      .gap(8)
      .items_center()
      .child(writing ? div().size(ROUND).flex_none() : this.round(t, "chat-mic-cancel", "x", "ghost", () => this.dict.cancel()))
      .child(
        h_flex()
          .flex_1()
          .min_w(0)
          .gap(2)
          .items_center()
          .justify_center()
          .children(writing ? [] : [0, 1, 2, 3, 4, 5, 6, 7, 8, 9].map(bar))
          .child(div().pl(8).text_size(TEXT.label).text_color(t.muted).child(writing ? "Writing it down…" : `Recording ${Math.floor(secs / 60)}:${String(secs % 60).padStart(2, "0")}`)),
      )
      .child(writing ? div().size(ROUND).flex_none() : this.round(t, "chat-mic-done", "mic", "rec", () => this.toggleDictation()));
  }

  /**
   * The composer, as Shepherdr draws its own: one rounded box holding the words, with the
   * + on the left of its bottom row, then what the coordinator runs on (the model button),
   * the mic and the round Send at the right. It grows with what is typed, to eight lines.
   *
   * Keys are taken here, before the text area has them: Enter sends, Alt+Enter and
   * Shift+Enter are new lines, Esc stops a working agent while the box is empty.
   */
  composer(t, colors) {
    // The box grows with what is in it, up to eight lines, then scrolls.
    const chars = Math.max(20, Math.floor((this.width - 2 * GUTTER - 24) / 7.5));
    const lines = Math.min(8, Math.max(1, lineCount(this.input.value(), chars)));
    if (lines !== this.inputRows) {
      this.inputRows = lines;
      this.input.set_rows?.(lines);
    }
    const sendable = (this.input.value().trim() !== "" || (this.files ?? []).length > 0) && this.space !== null;
    const recording = (this.dict?.state ?? "idle") !== "idle";
    const coordinator = this.space === COORDINATOR && this.selection() !== null;
    return this.column(
      div()
        .w_full()
        .pt(6)
        .pb(12)
        .child(
          v_flex()
            .id("chat-composer")
            .w_full()
            .rounded(10)
            .border_1()
            .border_color((this.boxFocused ?? false) ? t.accent : (t.input ?? t.border))
            .bg(t.background)
            .on_key_down((e, cx) => {
              const action = keyAction(e);
              if (action === "send") {
                cx.stop_propagation();
                this.enter();
                return;
              }
              if (action === "newline") {
                cx.stop_propagation();
                this.input.replace("\n");
                cx.notify();
                return;
              }
              // Esc takes the quote off first; Alt+R replies to the newest message, again for the one before.
              if (String(e?.key ?? "").toLowerCase() === "escape" && this.quote) {
                cx.stop_propagation();
                this.cancelQuote();
                return;
              }
              if (e?.modifiers?.alt && String(e?.key ?? "").toLowerCase() === "r") {
                cx.stop_propagation();
                const held = this.quote ? (this.shownRows ?? []).filter((row) => row.kind === "message" && row.message.role !== "news") : [];
                const at = held.findIndex((row) => row.key === this.quote?.key);
                this.replyTo(this.quote && at > 0 ? held.length - at + 1 : 1);
                return;
              }
              if (String(e?.key ?? "").toLowerCase() === "escape" && this.working() && this.input.value().trim() === "") {
                cx.stop_propagation();
                this.stop();
              }
            })
            .on_drop((e, cx) => {
              this.addFiles(files.entries(e.paths ?? []));
              this.input.focus();
              cx.notify();
            })
            .child(this.quoteStrip(t) ?? div())
            .child(this.tiles(t) ?? div())
            .child(
              div()
                .id("chat-words")
                .w_full()
                .px(12)
                .pt(9)
                .pb(4)
                .on_click(() => this.input.focus())
                .child(Textarea.new(this.input).w_full().text_size(TEXT.body).text_color(t.foreground)),
            )
            .child(
              recording
                ? this.recordingRow(t)
                : h_flex()
                    .h(36)
                    .pl(6)
                    .pr(6)
                    .gap(4)
                    .items_center()
                    .child(this.round(t, "chat-attach", "plus", "ghost", () => this.pickFiles()))
                    .child(
                      div()
                        .flex_1()
                        .min_w(0)
                        .truncate()
                        .text_size(TEXT.label)
                        .text_color(colors.red)
                        .child(this.dict?.error ?? ""),
                    )
                    .when(coordinator, (el) =>
                      el.child(
                        h_flex()
                          .id("chat-model-pick")
                          .h(ROUND)
                          .pl(8)
                          .pr(5)
                          .gap(4)
                          .min_w(0)
                          .max_w(280)
                          .items_center()
                          .rounded(6)
                          .text_size(TEXT.label)
                          .font_medium()
                          .text_color(t.muted)
                          .cursor_pointer()
                          .hover((s) => s.bg(t.hover).text_color(t.foreground))
                          .on_mouse_down("left", (event) => {
                            this.pickRec.at =
                              event?.bounds ??
                              (event?.position ? { x: event.position.x - 40, y: event.position.y - 14, width: 80, height: 28 } : null);
                          })
                          .on_click(clickPress(() => this.openModelMenu(this.pickRec.at ?? null)))
                          .child(div().min_w(0).whitespace_nowrap().truncate().child(this.modelWords()))
                          .child(svg(iconFile("chevron-down")).size(12).flex_none()),
                      ),
                    )
                    .when(this.micOn === true, (el) => el.child(this.round(t, "chat-mic", "mic", "ghost", () => this.toggleDictation())))
                    .child(
                      this.round(t, "chat-send", this.sending ? "spinner" : "send", sendable ? "solid" : "off", () => this.send()),
                    ),
            ),
        ),
    );
  }
}
