// The board, live: one read of the run (`/api/state`, which carries the open asks), kept fresh
// by the change feed, with the toasts its events ask for.
//
// One hook feeds the whole shell — the list, the thread, the needs-you column
// and the toasts — so a change is read once and every view agrees about it. A
// failed read keeps what is drawn and says so; it never blanks the board.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import type { ApiClient } from "../api/client";
import { ApiError } from "../api/client";
import { useLiveRefresh } from "../api/useLive";
import type { AskListDto, ChangeDto, SnapshotDto } from "../gen";
import { dismiss, fromSnapshot, mergeNews, passItem, type NewsItem, type Toast } from "./toasts";

/** What a screen can show about the board. */
export interface Board {
  /** `loading` until the first answer, then `ready`, or `error` when there never was one. */
  phase: "loading" | "ready" | "error";
  /** The folded run, once read. */
  state: SnapshotDto | null;
  /** The asks waiting for an answer. */
  asks: AskListDto | null;
  /** Why the last read failed, in the service's words. */
  error: string | null;
  /** True when the board on screen may be behind: a failed read or a feed that cannot hear shprd. */
  stale: boolean;
  /** True when the service was updated while this page was open: reload for the new app. */
  outdated: boolean;
  /** When the board was last read, ms since the epoch; null before the first read. */
  updatedAt: number | null;
  /** Reads the board again now. */
  reload: () => Promise<void>;
  /** The toasts held, newest last (the view filters by time). */
  toasts: Toast[];
  /** The toast ids a person closed. */
  dismissed: ReadonlySet<string>;
  /** Closes one toast. */
  dismissToast: (id: string) => void;
  /** Shows a toast for something this page did itself (a task it added). */
  tell: (item: NewsItem) => void;
}

/** A failure in words a person can read. */
export function reason(error: unknown): string {
  if (error instanceof ApiError) {
    return error.status === 0 ? "Can't reach shprd. Is the service running?" : error.message;
  }
  return error instanceof Error ? error.message : "Something went wrong.";
}

/** Follows the run for as long as the caller is mounted. */
export function useBoard(client: ApiClient): Board {
  const [state, setState] = useState<SnapshotDto | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [toasts, setToasts] = useState<Toast[]>([]);
  const [dismissed, setDismissed] = useState<ReadonlySet<string>>(new Set());
  const [linkLost, setLinkLost] = useState(false);
  const [outdated, setOutdated] = useState(false);
  const [updatedAt, setUpdatedAt] = useState<number | null>(null);
  // The log's last sequence when the page first read it: an event at or before
  // it is history, never news.
  const floor = useRef<number | null>(null);
  const [failures, setFailures] = useState(0);
  const alive = useRef(true);

  const passTold = useRef<string | null>(null);

  const absorb = useCallback((events: ChangeDto["events"], snapshot: SnapshotDto) => {
    let items = fromSnapshot(
      events.filter((event) => floor.current === null || event.seq > floor.current),
      snapshot,
    );
    // A pass that keeps failing the same way is told once, not again each time its
    // toast ages out; when it recovers, a later failure is news again, even after
    // the first was dismissed (ND10).
    const pass = passItem(snapshot);
    if (pass === null) {
      const gone = passTold.current;
      if (gone !== null) {
        passTold.current = null;
        setDismissed((set) => {
          if (!set.has(gone)) return set;
          const next = new Set(set);
          next.delete(gone);
          return next;
        });
      }
    } else if (passTold.current === pass.id) {
      items = items.filter((item) => item.id !== pass.id);
    } else {
      passTold.current = pass.id;
    }
    if (items.length > 0) {
      setToasts((list) => mergeNews(list, items));
    }
  }, []);

  // One read in flight and at most one queued behind it (audit D44): a burst of
  // notices is two reads, not one each, and every notice's events still reach
  // the toasts. A read names the version held, so an unchanged board is a `304`
  // with no body and no re-render.
  const held = useRef<SnapshotDto | null>(null);
  const inflight = useRef<Promise<void> | null>(null);
  const queued = useRef<ChangeDto["events"] | null>(null);
  const failing = useRef(false);

  const readOnce = useCallback(
    async (events: ChangeDto["events"]) => {
      try {
        // The snapshot carries the open asks, so one read tells the whole board
        // and a failed read never leaves a half-fresh one.
        const next = await client.stateSince(held.current?.version ?? null);
        if (!alive.current) {
          return;
        }
        const board = next ?? held.current;
        if (board === null) {
          return;
        }
        // The floor is set before the events are absorbed: a page opened during a
        // restart reads its first board with the whole log a poll from 0 brought,
        // which is history, not news (ND8).
        if (floor.current === null) {
          floor.current = board.seq;
        }
        absorb(events, board);
        live.seed(board.seq);
        if (next !== null) {
          held.current = next;
          setState(next);
        }
        // An unchanged board changes nothing drawn, unless it ends a failure.
        if (next !== null || failing.current) {
          setUpdatedAt(Date.now());
        }
        failing.current = false;
        setError(null);
        setFailures(0);
      } catch (failure) {
        if (alive.current) {
          failing.current = true;
          setFailures((n) => n + 1);
          setError(reason(failure));
        }
      }
    },
    [client, absorb],
  );

  const load = useCallback(
    (events: ChangeDto["events"] = []): Promise<void> => {
      if (inflight.current !== null) {
        queued.current = [...(queued.current ?? []), ...events];
        return inflight.current;
      }
      const run = (async () => {
        let batch = events;
        try {
          for (;;) {
            await readOnce(batch);
            if (queued.current === null) {
              break;
            }
            batch = queued.current;
            queued.current = null;
          }
        } finally {
          inflight.current = null;
        }
      })();
      inflight.current = run;
      return run;
    },
    [readOnce],
  );

  useEffect(() => {
    alive.current = true;
    void load();
    return () => {
      alive.current = false;
    };
  }, [load]);

  const live = useLiveRefresh(
    client,
    (change) => {
      void load(change.events);
    },
    { onLink: (connected) => setLinkLost(!connected), onVersion: () => setOutdated(true) },
  );

  // A failed read is retried on a growing wait (2 s, 4 s … 30 s) instead of
  // waiting for a notice that, after a restart, may never come.
  useEffect(() => {
    if (error === null) {
      return undefined;
    }
    const wait = Math.min(30_000, 2_000 * 2 ** Math.min(failures, 4));
    const timer = setTimeout(() => void load(), wait);
    return () => clearTimeout(timer);
  }, [error, failures, load]);

  const reload = useCallback(() => load(), [load]);
  const dismissToast = useCallback((id: string) => {
    setDismissed((set) => new Set(set).add(id));
    setToasts((list) => dismiss(list, id));
  }, []);

  const tell = useCallback((item: NewsItem) => {
    setToasts((list) => mergeNews(list, [item]));
  }, []);

  const asks = useMemo<AskListDto | null>(() => (state === null ? null : { asks: state.asks }), [state]);

  return {
    phase: state !== null ? "ready" : error !== null ? "error" : "loading",
    state,
    asks,
    error,
    stale: error !== null || linkLost,
    outdated,
    updatedAt,
    reload,
    toasts,
    dismissed,
    dismissToast,
    tell,
  };
}
