// Reading and sending one space's conversation.

import { useCallback, useEffect, useRef, useState } from "react";

import { ApiError, type ApiClient } from "../api/client";
import { useLiveRefresh } from "../api/useLive";
import { empty, fold, outgoing, prepend, settle, type Chat } from "./chatModel";

/** How often the chat reads when the change feed cannot hear the service, ms. */
export const FLOOR_MS = 3000;

/**
 * How often the chat reads while the feed hears the service, ms.
 *
 * The service pokes the feed when the agent's record grows, so a notice is what
 * wakes the chat; this slow floor only covers a record it is not watching yet.
 * A hidden page reads on neither (audit D44: it polled every 3 s, seen or not).
 */
export const LINKED_FLOOR_MS = 15_000;

/** How many pages one look takes before leaving the rest to the next. */
const PAGES = 4;

/** What the chat screen is showing. */
export interface ChatState {
  /** Nothing has been read for this space yet. */
  loading: boolean;
  chat: Chat;
  /** Why the last read failed; the messages already read stay drawn. */
  failure: string | null;
  /** Why the last send was refused; the words stay in the composer. */
  refusal: string | null;
  sending: boolean;
  /** The words of the last line sent, to put back when it fails delivery. */
  lastSent: string;
  /** Types `text` into the agent; resolves true when it went. */
  send: (text: string) => Promise<boolean>;
  /** Whether the last send was refused for a stale password and is held until one is entered. */
  needsPassword: boolean;
  /** Sends the held line once, after the password was accepted; resolves true when it went. */
  sendHeld: () => Promise<boolean>;
  /** Drops the held line (the prompt was dismissed); the words stay in the composer. */
  dropHeld: () => void;
  /** Reads again now. */
  retry: () => void;
  /** Loads the page of messages before the first one drawn. */
  loadOlder: (onPrepended?: (added: number) => void) => Promise<void>;
  /** Whether an earlier page is being read. */
  loadingOlder: boolean;
  /** Whether the last read of an earlier page failed (cleared by a read that works). */
  olderFailed: boolean;
  /** Back at the newest messages: drops the earlier pages held in front. */
  trimOlder: () => void;
}

function wording(err: unknown): string {
  if (err instanceof ApiError) {
    return err.message;
  }
  return err instanceof Error ? err.message : "the service did not answer";
}

/** The conversation of `space`, kept fresh. */
export function useChat(client: ApiClient, space: string): ChatState {
  const [chat, setChat] = useState<Chat>(() => empty(space));
  const [loading, setLoading] = useState(true);
  const [failure, setFailure] = useState<string | null>(null);
  const [refusal, setRefusal] = useState<string | null>(null);
  const [sending, setSending] = useState(false);
  const [lastSent, setLastSent] = useState("");
  const [needsPassword, setNeedsPassword] = useState(false);
  // The one line a stale password refused: sent once after the login that asked for it.
  const heldLine = useRef<ReturnType<typeof outgoing>>(null);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [olderFailed, setOlderFailed] = useState(false);
  const reading = useRef(false);
  const held = useRef<Chat>(chat);
  const current = useRef(space);
  // The generation of the space whose read is in flight, or -1. A switch of
  // space starts a new generation and never clears a read still running for the old one.
  const generation = useRef(0);
  const busy = useRef(-1);
  // Whether the change feed hears the service, and when the last read began.
  const linked = useRef(false);
  const lastRead = useRef(0);

  const refresh = useCallback(async () => {
    const mine = generation.current;
    if (busy.current === mine) {
      return;
    }
    busy.current = mine;
    lastRead.current = Date.now();
    const asked = current.current;
    try {
      for (let page = 0; page < PAGES; page += 1) {
        const answer = await client.chat(asked, held.current.cursor);
        // The person moved to another space while this was in flight, or away and
        // back (A to B to A): the generation tells a read of the first A from the
        // fresh chat's (D42).
        if (asked !== current.current || mine !== generation.current) {
          return;
        }
        held.current = fold(held.current, answer);
        setChat(held.current);
        if (!held.current.more) {
          break;
        }
      }
      setFailure(null);
    } catch (err) {
      if (asked === current.current && mine === generation.current) {
        setFailure(wording(err));
      }
    } finally {
      if (busy.current === mine) {
        busy.current = -1;
      }
      if (asked === current.current && mine === generation.current) {
        setLoading(false);
      }
    }
  }, [client]);

  // A different space is a different conversation: start over from its first page.
  useEffect(() => {
    current.current = space;
    held.current = empty(space);
    setChat(held.current);
    setLoading(true);
    setFailure(null);
    setRefusal(null);
    heldLine.current = null;
    setNeedsPassword(false);
    setOlderFailed(false);
    generation.current += 1;
    void refresh();
  }, [space, refresh]);

  useEffect(() => {
    const timer = setInterval(() => {
      if (typeof document !== "undefined" && document.visibilityState === "hidden") {
        return;
      }
      const floor = linked.current ? LINKED_FLOOR_MS : FLOOR_MS;
      if (Date.now() - lastRead.current >= floor - 50) {
        void refresh();
      }
    }, FLOOR_MS);
    // A page that comes back into view catches up at once.
    const onShow = () => {
      if (document.visibilityState === "visible") {
        void refresh();
      }
    };
    document.addEventListener("visibilitychange", onShow);
    return () => {
      clearInterval(timer);
      document.removeEventListener("visibilitychange", onShow);
    };
  }, [refresh]);

  useLiveRefresh(client, () => void refresh(), {
    onLink: (connected) => {
      linked.current = connected;
    },
  });

  const post = useCallback(
    async (body: NonNullable<ReturnType<typeof outgoing>>) => {
      setSending(true);
      setRefusal(null);
      try {
        await client.sendChat(body, { inlineReauth: true });
        if (held.current.delivery !== null) {
          held.current = { ...held.current, delivery: null };
          setChat(held.current);
        }
        heldLine.current = null;
        setNeedsPassword(false);
        setSending(false);
        void refresh();
        return true;
      } catch (err) {
        if (err instanceof ApiError && err.code === "reauth") {
          // Held, not lost: the password is asked beside the composer and the line goes after it.
          heldLine.current = body;
          setNeedsPassword(true);
        } else if (err instanceof ApiError && err.code === "network") {
          // No answer is not a refusal: the service may have taken the line. Say so, and read
          // the chat now so a line that did arrive shows before anyone presses send again. The
          // composer empties (true) so a second press cannot send the line twice.
          setRefusal(`${wording(err)}. Your message may have gone through: check the chat above before sending it again.`);
          void refresh();
          setSending(false);
          return true;
        } else {
          // The words stay in the composer: a refused line is retyped, not lost.
          setRefusal(wording(err));
        }
        setSending(false);
        return false;
      }
    },
    [client, refresh],
  );

  const send = useCallback(
    async (text: string) => {
      const body = outgoing(current.current, text);
      if (body === null) {
        return false;
      }
      heldLine.current = null;
      setNeedsPassword(false);
      setLastSent(text);
      return post(body);
    },
    [post],
  );

  const sendHeld = useCallback(async () => {
    const body = heldLine.current;
    heldLine.current = null;
    setNeedsPassword(false);
    return body === null ? false : post(body);
  }, [post]);

  const dropHeld = useCallback(() => {
    heldLine.current = null;
    setNeedsPassword(false);
  }, []);

  const loadOlder = useCallback(async (onPrepended?: (added: number) => void) => {
    const asked = current.current;
    const before = held.current.older;
    if (before === null || before === "" || reading.current) {
      return;
    }
    reading.current = true;
    setLoadingOlder(true);
    setOlderFailed(false);
    try {
      const answer = await client.chat(asked, held.current.cursor, before);
      if (asked === current.current && held.current.older === before) {
        held.current = prepend(held.current, answer);
        setChat(held.current);
        setFailure(null);
        // In the same batch as the page, so the window takes it before a draw.
        onPrepended?.(answer.messages.length);
      }
    } catch (err) {
      if (asked === current.current) {
        setOlderFailed(true);
      }
    } finally {
      reading.current = false;
      setLoadingOlder(false);
    }
  }, [client]);

  const trimOlder = useCallback(() => {
    const next = settle(held.current);
    if (next !== held.current) {
      held.current = next;
      setChat(next);
    }
  }, []);

  return { trimOlder, loading, chat, failure, refusal, sending, lastSent, send, needsPassword, sendHeld, dropHeld, retry: () => void refresh(), loadOlder, loadingOlder, olderFailed };
}
