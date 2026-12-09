// The chat view: one agent's conversation as bubbles, and a composer.
//
// Words and shapes are the Herdr window's (`shprd-chat`, ported from
// Shepherdr's `mods/chat/main.js`, MIT, commit a3f327a): the agent's words at the
// left, the person's at the right in an accent tint, markdown in the bubble, tool
// calls folded under the reply, "Show more" under a long reply, and a composer
// with a round send. Markdown is drawn through DOMPurify, never as raw HTML.

import { useEffect, useLayoutEffect, useMemo, useRef, useState, type FormEvent, type KeyboardEvent } from "react";

import { ApiError, type ApiClient } from "../api/client";
import type { ChatMessageDto } from "../gen";
import {
  COORDINATOR,
  WORDS,
  afterAppend,
  afterPrepend,
  attachmentName,
  emptyWords,
  fillStep,
  folding,
  growUp,
  mine,
  newestWindow,
  excerptOf,
  splitQuote,
  withQuote,
  type Quote,
  scrollDown,
  timeline,
  toolLine,
  when,
  WINDOW,
  WINDOW_STEP,
  windowRange,
} from "./chatModel";
import { AskCard } from "../tasks/AskCard";
import type { Card } from "../tasks/asks";
import { onCopyClick, renderMarkdown } from "./markdown";
import { InlinePassword } from "../screens/InlinePassword";
import { useChat } from "./useChat";

/** How long "Sent" stands before a question the record still shows waiting gets its buttons back (the window's grace). */
export const ANSWER_GRACE_MS = 6000;

/** Props of [`ChatView`]. */
export interface ChatViewProps {
  client: ApiClient;
  /** `coordinator` or a task id. */
  space: string;
  /** The cards waiting for an answer in this space, shown among the messages. */
  cards?: Card[];
  /** An answer to a card went through: the board should be read again. */
  onAnswered?: () => Promise<void> | void;
  /** A card's Review: opens the task's Accept card. */
  onReview?: (task: string) => void;
  /** What the person calls the coordinator (its role's name). */
  coordinatorName?: string;
}

/** The composer's hint, by whose chat this is. */
export function placeholderFor(space: string, coordinatorName: string = "the coordinator"): string {
  return space === COORDINATOR ? `Message ${coordinatorName}` : "Message the agent";
}

/** One space's chat. */
export function ChatView({ client, space, cards = [], onAnswered, coordinatorName = "the coordinator", onReview }: ChatViewProps) {
  const { loading, chat, failure, refusal, sending, lastSent, send, needsPassword, sendHeld, dropHeld, retry, loadOlder, loadingOlder, olderFailed, trimOlder } =
    useChat(client, space);
  // The words a held line was made from, so the composer empties only if they were not edited since.
  const heldDraft = useRef("");
  const [draft, setDraft] = useState("");
  // The terminal question just answered (its id), until the record moves on; and why a press failed.
  const [answered, setAnswered] = useState<string | null>(null);
  const [answerFailure, setAnswerFailure] = useState<string | null>(null);
  // A dialog answer the service refused for a stale password: held, asked inline, sent once after the login.
  const [heldAnswer, setHeldAnswer] = useState<{ id: string; option: number } | null>(null);
  // The message the next send replies to, shown as a strip above the composer.
  const [quote, setQuote] = useState<Quote | null>(null);
  const [opened, setOpened] = useState<ReadonlySet<string>>(new Set());
  const scroller = useRef<HTMLDivElement>(null);
  const pinned = useRef(true);
  const composer = useRef<HTMLTextAreaElement>(null);
  const graceTimer = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(
    () => () => {
      if (graceTimer.current !== null) {
        clearTimeout(graceTimer.current);
      }
    },
    [],
  );

  async function answer(id: string, option: number) {
    setAnswerFailure(null);
    setAnswered(id);
    if (graceTimer.current !== null) {
      clearTimeout(graceTimer.current);
    }
    setHeldAnswer(null);
    try {
      await client.answerChat({ space, id, option }, { inlineReauth: true });
      retry();
      // The keys are pressed blind: a question the record still shows after the grace was not taken.
      graceTimer.current = setTimeout(() => {
        setAnswered((now) => (now === id ? null : now));
      }, ANSWER_GRACE_MS);
    } catch (failure) {
      setAnswered(null);
      if (failure instanceof ApiError && failure.code === "reauth") {
        setHeldAnswer({ id, option });
        return;
      }
      setAnswerFailure(failure instanceof Error ? failure.message : "The answer did not go through.");
    }
  }

  // A different space starts with an empty composer and folds closed.
  useEffect(() => {
    setDraft("");
    setQuote(null);
    setAnswered(null);
    setAnswerFailure(null);
    setOpened(new Set());
    if (graceTimer.current !== null) {
      clearTimeout(graceTimer.current);
    }
    pinned.current = true;
    setWin(newestWindow());
    setNearTop(false);
  }, [space]);

  const allRows = useMemo(() => timeline(chat, cards), [chat, cards]);
  // Only a window of the timeline is drawn: the newest rows, grown upward on
  // scroll and shrunk back at the bottom.
  const [win, setWin] = useState(newestWindow);
  // Rows that arrive at the end while the reader is up in history must not slide the drawn slice.
  const [seen, setSeen] = useState({ len: allRows.length, first: allRows[0]?.key ?? "" });
  const first = allRows[0]?.key ?? "";
  if (seen.len !== allRows.length || seen.first !== first) {
    setSeen({ len: allRows.length, first });
    if (seen.first === first && allRows.length > seen.len) {
      setWin((now) => afterAppend(now, allRows.length - seen.len));
    }
  }
  const { start, end } = windowRange(win, allRows.length);
  const rows = useMemo(() => allRows.slice(start, end), [allRows, start, end]);
  const atBottom = win.below === 0;
  // The row at the top of the view and how far down it sat, to put it back after the window moves.
  const anchor = useRef<{ key: string; top: number } | null>(null);

  function remember() {
    const el = scroller.current;
    if (!el) {
      return;
    }
    const box = el.getBoundingClientRect().top;
    for (const child of Array.from(el.querySelectorAll<HTMLElement>("[data-key]"))) {
      const top = child.getBoundingClientRect().top - box;
      if (top + child.offsetHeight > 0) {
        anchor.current = { key: child.dataset.key ?? "", top };
        return;
      }
    }
    anchor.current = null;
  }

  // The window moved: keep the message the person was reading where it was.
  useLayoutEffect(() => {
    const el = scroller.current;
    const held = anchor.current;
    anchor.current = null;
    if (!el || held === null || pinned.current) {
      return;
    }
    const child = Array.from(el.querySelectorAll<HTMLElement>("[data-key]")).find((node) => node.dataset.key === held.key);
    if (child) {
      el.scrollTop += child.getBoundingClientRect().top - el.getBoundingClientRect().top - held.top;
    }
  }, [start, end]);

  // The window reaches the oldest message held: read the page before it.
  const wantsOlder = start === 0 && chat.older !== null && chat.older !== "";
  const [nearTop, setNearTop] = useState(false);
  useEffect(() => {
    if (wantsOlder && nearTop && !loadingOlder && !olderFailed) {
      remember();
      void loadOlder((added) => setWin((now) => afterPrepend(now, added)));
    }
  }, [wantsOlder, nearTop, loadingOlder, olderFailed, chat.older, loadOlder]);

  // A reply that streams grows in place (same key): the end stays in view too.
  const lastRow = allRows[allRows.length - 1];
  const tailSize = lastRow?.kind === "message" ? (lastRow.message.text?.length ?? 0) : 0;
  // Stay at the newest message unless the person scrolled up to read.
  useEffect(() => {
    const el = scroller.current;
    if (el && pinned.current && atBottom) {
      el.scrollTop = el.scrollHeight;
    }
  }, [allRows.length, allRows[allRows.length - 1]?.key, tailSize, space, atBottom]);

  // SHP-303: following lets go only on the person's own input (wheel up, touch, a
  // scroll key, a press on the scrollbar), never on what an offset looks like: a
  // reply laid out taller or a collapse clamping the offset is layout, and a
  // following chat goes back to its end. Reaching the bottom follows again.
  const grabbed = useRef(false);
  function letGo() {
    pinned.current = false;
  }
  // A release outside the scroller never reaches its onPointerUp: end the grab anywhere.
  useEffect(() => {
    const end = () => {
      grabbed.current = false;
    };
    window.addEventListener("pointerup", end);
    window.addEventListener("pointercancel", end);
    return () => {
      window.removeEventListener("pointerup", end);
      window.removeEventListener("pointercancel", end);
    };
  }, []);

  function onScroll(el: HTMLDivElement) {
    const fromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    if (atBottom && fromBottom < 48) {
      pinned.current = true;
    } else if (grabbed.current) {
      pinned.current = false;
    } else if (pinned.current && atBottom) {
      el.scrollTop = el.scrollHeight;
    }
    const top = el.scrollTop < 240;
    setNearTop(top);
    if (top) {
      if (start > 0) {
        remember();
        setWin((now) => growUp(now, allRows.length));
      }
    } else if (win.below > 0 ? fromBottom < 240 : win.size > WINDOW && fromBottom < 48) {
      // Back toward the newest rows: the far end of the window drops off.
      remember();
      setWin((now) => scrollDown(now, fromBottom));
      if (win.below <= WINDOW_STEP || fromBottom < 48) {
        trimOlder();
      }
    }
  }

  // Short content never scrolls, so ask the same question after each draw; and
  // a window that does not fill the scroller has no scroll event to ask for
  // more, so it grows, then fetches, until it overflows or the start is reached.
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el) {
      return;
    }
    setNearTop(el.scrollTop < 240);
    const step = fillStep(win, allRows.length, chat.older, el);
    if (step === "grow") {
      setWin((now) => growUp(now, allRows.length));
    } else if (step === "fetch" && !loadingOlder && !olderFailed) {
      void loadOlder((added) => setWin((now) => afterPrepend(now, added)));
    }
  }, [start, end, allRows.length, chat.older, loadingOlder, olderFailed]);

  function toggle(key: string) {
    setOpened((now) => {
      const next = new Set(now);
      if (next.has(key)) {
        next.delete(key);
      } else {
        next.add(key);
      }
      return next;
    });
  }

  async function submit(event?: FormEvent) {
    event?.preventDefault();
    if (draft.trim() === "" || sending) {
      return;
    }
    heldDraft.current = draft;
    if (await send(withQuote(quote, draft.trim()))) {
      setDraft("");
      setQuote(null);
      pinned.current = true;
    }
  }

  async function sendAfterLogin() {
    if (await sendHeld()) {
      setQuote(null);
      setDraft((now) => (now === heldDraft.current ? "" : now));
      pinned.current = true;
    }
  }

  /** Reply to a message: its author and an excerpt go above the composer. */
  function reply(message: ChatMessageDto, key: string) {
    const author = mine(message) ? "You" : space === COORDINATOR ? coordinatorName : "Agent";
    setQuote({ author, excerpt: excerptOf(splitQuote(message.text).body), key });
    composer.current?.focus();
  }

  /** Scroll the quoted message into view, when it is among the rows drawn. */
  function showQuoted(key: string) {
    const node = Array.from(scroller.current?.querySelectorAll<HTMLElement>("[data-key]") ?? []).find((el) => el.dataset.key === key);
    node?.scrollIntoView?.({ block: "center", behavior: "smooth" });
  }

  function onKey(event: KeyboardEvent<HTMLTextAreaElement>) {
    if (event.key === "Escape" && quote !== null) {
      event.preventDefault();
      setQuote(null);
      return;
    }
    // Enter sends, as in the window's composer; Shift-Enter is a new line.
    if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) {
      event.preventDefault();
      void submit();
    }
  }

  // A line that failed delivery after it was accepted: say so in any chat and
  // put the words back when the composer is empty.
  const delivery = chat.delivery;
  useEffect(() => {
    if (delivery !== null && lastSent !== "") {
      setDraft((now) => (now === "" ? lastSent : now));
    }
  }, [delivery, lastSent]);

  const said = refusal ?? failure ?? delivery ?? (chat.messages.length === 0 && !loading ? chat.note : null);

  return (
    <section className="chat" aria-label={`Chat with ${space === COORDINATOR ? coordinatorName : space}`}>
      <div
        className="chat-rows"
        ref={scroller}
        tabIndex={0}
        onScroll={(event) => onScroll(event.currentTarget)}
        onWheel={(event) => {
          if (event.deltaY < 0) letGo();
        }}
        onTouchMove={letGo}
        onKeyDown={(event) => {
          if (["PageUp", "Home", "ArrowUp"].includes(event.key)) letGo();
        }}
        onPointerDown={(event) => {
          // A press on the scroller itself (not a row) is the scrollbar's thumb or track.
          grabbed.current = event.target === event.currentTarget;
        }}
        onPointerUp={() => {
          grabbed.current = false;
        }}
      >
        {loading && chat.messages.length === 0 ? (
          <p className="chat-empty" role="status" aria-busy="true">
            Reading the conversation…
          </p>
        ) : rows.length === 0 ? (
          <div className="chat-empty" data-state="empty">
            <p className="chat-empty-title">{WORDS.emptyTitle}</p>
            <p className="chat-empty-note">{emptyWords(space)}</p>
          </div>
        ) : (
          <>
            {olderFailed && !loadingOlder ? (
              <p className="chat-older" data-testid="chat-older-failed" role="alert">
                Earlier messages did not load.{" "}
                <button
                  type="button"
                  className="quiet chat-retry"
                  onClick={() => {
                    remember();
                    void loadOlder((added) => setWin((now) => afterPrepend(now, added)));
                  }}
                >
                  Retry
                </button>
              </p>
            ) : null}
            {loadingOlder ? (
              <p className="chat-older" data-testid="chat-older" role="status">
                Loading earlier…
              </p>
            ) : null}
          {rows.map((row) =>
            row.kind === "top" ? (
              <p key={row.key} data-key={row.key} className="chat-top">
                {WORDS.top}
              </p>
            ) : row.kind === "card" ? (
              <div key={row.key} data-key={row.key} className="chat-card">
              <AskCard
                client={client}
                card={row.card}
                onAnswered={async () => void (await onAnswered?.())}
                onReview={onReview}
                onReply={() => composer.current?.focus()}
              />
              </div>
            ) : (
              <Bubble
                key={row.key}
                rowKey={row.key}
                message={row.message}
                open={opened.has(row.key)}
                onToggle={() => toggle(row.key)}
                onReply={() => reply(row.message, row.key)}
              />
            ),
          )}
          </>
        )}
      </div>

      {chat.question !== null ? (
        <div className="chat-said" role="status" data-kind="note" data-testid="chat-question">
          <strong>The agent is waiting on a question in its terminal: </strong>
          {chat.question.header !== "" ? `${chat.question.header} — ` : ""}
          {chat.question.question}
          {chat.question.answerable ? null : (
            <span className="dim">
              {chat.question.options.length > 0
                ? ` (${chat.question.options.map((option) => option.label).join(" / ")})`
                : ""}
            </span>
          )}
          {chat.question.answerable ? (
            <span className="chat-question-options">
              {answered === chat.question.id ? (
                <span className="dim"> Sent, waiting for the agent.</span>
              ) : (
                chat.question.options.map((option, index) => (
                  <button
                    key={option.label}
                    type="button"
                    className="plain-button"
                    title={option.description}
                    onClick={() => void answer(chat.question!.id, index + 1)}
                  >
                    {option.label}
                  </button>
                ))
              )}
            </span>
          ) : null}
          {answerFailure !== null ? (
            <span className="chat-said" role="alert" data-kind="problem">
              {answerFailure}
            </span>
          ) : null}
        </div>
      ) : null}

      {said !== null ? (
        <p className="chat-said" role="status" data-kind={refusal !== null || failure !== null || delivery !== null ? "problem" : "note"}>
          {said}
          {failure !== null && refusal === null ? (
            <button type="button" className="quiet chat-retry" onClick={retry}>
              Try again
            </button>
          ) : null}
        </p>
      ) : null}

      {heldAnswer !== null ? (
        <InlinePassword
          client={client}
          onAccepted={() => {
            const held = heldAnswer;
            setHeldAnswer(null);
            void answer(held.id, held.option);
          }}
          onCancel={() => setHeldAnswer(null)}
        />
      ) : null}

      {needsPassword ? <InlinePassword client={client} onAccepted={() => void sendAfterLogin()} onCancel={dropHeld} /> : null}

      {quote !== null ? (
        <div className="chat-quote" data-testid="chat-quote" onKeyDown={(event) => {
          if (event.key === "Escape") {
            setQuote(null);
            composer.current?.focus();
          }
        }}>
          <button type="button" className="chat-quote-body" aria-label={`Replying to ${quote.author}: show the message`} onClick={() => showQuoted(quote.key)}>
            <strong className="chat-quote-author">{quote.author}</strong>
            <span className="chat-quote-text">{quote.excerpt}</span>
          </button>
          <button type="button" className="quiet chat-quote-cancel" aria-label="Cancel reply" onClick={() => { setQuote(null); composer.current?.focus(); }}>
            ×
          </button>
        </div>
      ) : null}

      <form className="chat-composer" onSubmit={(event) => void submit(event)}>
        <textarea
          ref={composer}
          className="chat-input"
          rows={1}
          value={draft}
          placeholder={placeholderFor(space, coordinatorName)}
          aria-label={placeholderFor(space, coordinatorName)}
          onChange={(event) => setDraft(event.target.value)}
          onKeyDown={onKey}
        />
        <button className="chat-send" type="submit" aria-label="Send" disabled={sending || draft.trim() === ""}>
          <span aria-hidden="true">↑</span>
        </button>
      </form>
    </section>
  );
}

/** One message: its words, its tool calls, its time. */
function Bubble({ message, rowKey, open, onToggle, onReply }: { message: ChatMessageDto; rowKey: string; open: boolean; onToggle: () => void; onReply: () => void }) {
  // A reply opens with its quote: drawn compactly above the words, not echoed in them.
  const split = useMemo(() => (mine(message) ? splitQuote(message.text) : { quote: null, body: message.text }), [message]);
  const shown = useMemo(() => folding(split.body, open), [split.body, open]);
  const html = useMemo(() => renderMarkdown(shown.text, mine(message)), [shown.text, message]);
  const time = when(message.at_ms);
  const files = message.attachments ?? [];
  return (
    <article className="chat-row" data-key={rowKey} data-from={message.role === "news" ? "news" : mine(message) ? "you" : "agent"}>
      {message.text.trim() !== "" || files.length > 0 ? (
        <div className="chat-line">
        <div className="chat-bubble">
          {split.quote !== null ? (
            <blockquote className="chat-quoted" data-testid="chat-quoted">
              {split.quote.author !== "" ? <strong>{split.quote.author}</strong> : null}
              <span>{split.quote.excerpt}</span>
            </blockquote>
          ) : null}
          {/* The markup is DOMPurify's output: a short tag list, http(s) links only. */}
          {split.body.trim() !== "" ? <div className="md" onClick={onCopyClick} dangerouslySetInnerHTML={{ __html: html }} /> : null}
          {files.length > 0 ? (
            <ul className="chat-files">
              {files.map((path, index) => (
                <li key={index} className="chat-file" title={path}>
                  <span aria-hidden="true">📎</span> {attachmentName(path)}
                </li>
              ))}
            </ul>
          ) : null}
          {shown.foldable ? (
            <button type="button" className="quiet chat-fold" onClick={onToggle}>
              {open ? WORDS.showLess : WORDS.showMore}
            </button>
          ) : null}
        </div>
        {message.role === "news" ? null : (
          <button type="button" className="quiet chat-reply" aria-label="Reply" title="Reply" onClick={onReply}>
            <span aria-hidden="true">↩</span> Reply
          </button>
        )}
        </div>
      ) : null}
      {message.tools.map((tool, index) => (
        <p key={index} className="chat-tool">
          → {toolLine(tool)}
        </p>
      ))}
      {time !== "" ? <p className="chat-time">{time}</p> : null}
    </article>
  );
}
