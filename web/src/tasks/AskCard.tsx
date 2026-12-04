// A question, permission or plan card (or an escalation) in a chat timeline,
// answered through `POST /api/asks/answer`.
//
// It mirrors the desktop chat's cards (`host/herdr-desktop/mods/shprd-chat`).
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `mods/chat/cards.js`
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik

import { useEffect, useRef, useState } from "react";

import { ApiError, type ApiClient } from "../api/client";
import { answerBody, footer, type Card, type CardButton } from "./asks";
import { reason } from "./useBoard";

/** A question, permission or plan card (or an escalation) in the timeline. */
export function AskCard({
  client,
  card,
  onAnswered,
  onReview,
  onReply,
}: {
  client: ApiClient;
  card: Card;
  onAnswered: () => Promise<void>;
  /** Opens the Accept card of a task (the `review` button); the button is not drawn without it. */
  onReview?: (task: string) => void;
  /** Puts the cursor in the chat's composer (the `reply` and `ask_assistant` buttons). */
  onReply?: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [typing, setTyping] = useState(false);
  const [draft, setDraft] = useState("");
  const [refusal, setRefusal] = useState<string | null>(null);
  // The listener that sends a refused answer again once the password dialog is done.
  const again = useRef<(() => void) | null>(null);
  useEffect(() => () => again.current?.(), []);

  /** Holds a refused send until the login; dismissing the prompt drops it. */
  function holdForLogin(send: () => void) {
    again.current?.();
    const offLogin = client.onLoggedIn(() => {
      off();
      send();
    });
    const offDismiss = client.onReauthDismissed(() => off());
    const off = () => {
      offLogin();
      offDismiss();
      again.current = null;
    };
    again.current = off;
  }

  async function answer(text: string) {
    const body = answerBody(card, text);
    if (body === null || busy) {
      return;
    }
    setBusy(true);
    setRefusal(null);
    try {
      await client.answerAsk(body);
      await onAnswered();
    } catch (error) {
      if (error instanceof ApiError && error.code === "reauth") {
        // The app's password dialog is up; the answer goes again once it is accepted.
        holdForLogin(() => void answer(text));
        setBusy(false);
        return;
      }
      setRefusal(reason(error));
      // A refused answer (already answered, expired) leaves a dead card: read the asks again.
      try {
        await onAnswered();
      } catch {
        // The refusal stays on the card.
      }
    }
    setBusy(false);
  }

  /** Whether the button can do something here: a service action, or a move this page can make. */
  function usable(button: CardButton): boolean {
    if (button.payload !== null) {
      return true;
    }
    if (button.local === "review") {
      return Boolean(onReview && card.task);
    }
    return button.local === "reply" && Boolean(onReply);
  }

  async function act(button: CardButton) {
    if (button.payload === null) {
      if (button.local === "review" && card.task) {
        onReview?.(card.task);
      } else if (button.local === "reply") {
        onReply?.();
      }
      return;
    }
    if (busy) {
      return;
    }
    if (button.confirm && !window.confirm(`${button.label.replace(/\u2026$/, "")}? This cannot be undone.`)) {
      return;
    }
    setBusy(true);
    setRefusal(null);
    try {
      await client.action(button.payload);
      await onAnswered();
    } catch (error) {
      if (error instanceof ApiError && error.code === "reauth") {
        // The app's password dialog is up; the action goes again once it is accepted.
        holdForLogin(() => void act({ ...button, confirm: false }));
        setBusy(false);
        return;
      }
      setRefusal(reason(error));
      // A refused action (already decided, the task moved) leaves a card the service
      // may have retired: read again, as a refused answer does (ND10).
      try {
        await onAnswered();
      } catch {
        // The refusal stays on the card.
      }
    }
    setBusy(false);
  }

  // Expiry is time, not data: tick so "5m left" counts down and an expired
  // card stops offering answers without waiting for the next change.
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (card.expires === null) {
      return undefined;
    }
    const timer = setInterval(() => setNow(Date.now()), 15_000);
    return () => clearInterval(timer);
  }, [card.expires]);
  const expired = card.expires !== null && card.expires <= now;
  // Nothing else re-reads when an ask runs out: the service stops listing it, and
  // the card goes at the next read instead of staying disabled (ND10).
  const reread = useRef(onAnswered);
  reread.current = onAnswered;
  useEffect(() => {
    if (expired) {
      void Promise.resolve(reread.current()).catch(() => undefined);
    }
  }, [expired]);
  const note = footer(card, now);
  return (
    <article className="ask-card" data-from={card.from} data-refused={refusal !== null} data-expired={expired} aria-label={card.title}>
      <header className="ask-card-head">
        <span className="ask-card-kind">{card.title}</span>
        <span className="grow" />
        {note !== "" ? <span className="dim small">{note}</span> : null}
      </header>
      <p className="ask-card-text">{card.text}</p>
      {card.verb !== null ? <p className="mono amber small">{card.verb}</p> : null}
      {card.options.length > 0 ? (
        <div className="ask-card-options">
          {card.options.map((option) => (
            <button
              key={option.answer}
              type="button"
              className="plain-button"
              disabled={busy || expired}
              onClick={() => void answer(option.answer)}
            >
              {option.label}
            </button>
          ))}
        </div>
      ) : null}
      {card.freeText ? (
        typing ? (
          <form
            className="ask-card-type"
            onSubmit={(event) => {
              event.preventDefault();
              void answer(draft);
            }}
          >
            <input
              className="input"
              aria-label="Your answer"
              placeholder="Type your answer"
              autoFocus
              value={draft}
              onChange={(event) => setDraft(event.target.value)}
            />
            <button type="submit" className="primary-button" disabled={busy || draft.trim() === ""}>
              Send
            </button>
            <button type="button" className="plain-button" onClick={() => setTyping(false)}>
              Cancel
            </button>
          </form>
        ) : (
          <button type="button" className="plain-button" disabled={busy || expired} onClick={() => setTyping(true)}>
            Type an answer
          </button>
        )
      ) : null}
      {card.buttons.some(usable) ? (
        <div className="ask-card-options">
          {card.buttons.map((button) =>
            !usable(button) ? null : (
              <button
                key={button.id}
                type="button"
                className="plain-button"
                disabled={busy}
                onClick={() => void act(button)}
              >
                {button.label}
              </button>
            ),
          )}
        </div>
      ) : null}
      {refusal !== null ? (
        <p className="accept-error" role="alert">
          {refusal}
        </p>
      ) : null}
    </article>
  );
}
