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
import { dismiss, fromSnapshot, mergeNews, type Toast } from "./toasts";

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
  const loadId = useRef(0);
  // The log's last sequence when the page first read it: an event at or before
  // it is history, never news.
  const floor = useRef<number | null>(null);
  const [failures, setFailures] = useState(0);
  const alive = useRef(true);

  const absorb = useCallback((events: ChangeDto["events"], snapshot: SnapshotDto) => {
    const items = fromSnapshot(
      events.filter((event) => floor.current === null || event.seq > floor.current),
      snapshot,
    );
    if (items.length > 0) {
      setToasts((list) => mergeNews(list, items));
    }
  }, []);

  const load = useCallback(
    async (events: ChangeDto["events"] = []) => {
      const id = ++loadId.current;
      try {
        // The snapshot carries the open asks, so one read tells the whole board
        // and a failed read never leaves a half-fresh one.
        const next = await client.state();
        if (!alive.current) {
          return;
        }
        // A superseded read still tells its events: their toasts are news even
        // when a newer read has already drawn the board.
        absorb(events, next);
        if (floor.current === null) {
          floor.current = next.seq;
        }
        live.seed(next.seq);
        if (id !== loadId.current) {
          return;
        }
        setState(next);
        setError(null);
        setUpdatedAt(Date.now());
        setFailures(0);
      } catch (failure) {
        if (alive.current && id === loadId.current) {
          setFailures((n) => n + 1);
          setError(reason(failure));
        }
      }
    },
    [client, absorb],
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
  };
}
