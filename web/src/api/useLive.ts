// React's view of the live feed: one feed per client, shared by every screen.

import { useEffect, useRef } from "react";

import type { ChangeDto } from "../gen";
import type { ApiClient } from "./client";
import { LiveFeed, type LiveClient, type LiveOptions } from "./live";

/** One subscriber of the shared feed. */
interface Listener {
  refresh: (change: ChangeDto) => void;
  onLink?: (connected: boolean) => void;
  onVersion?: (version: string) => void;
}

/**
 * The page's one feed for a client, and who listens to it.
 *
 * Every screen used to open its own socket (the shell, the Graph, the Chat
 * screen's picker, each chat view): up to four connections each told the same
 * notice (audit D44). Now the first screen that listens opens it, every later one
 * shares it, and the last to leave closes it.
 */
class Hub {
  readonly listeners = new Set<Listener>();
  readonly feed: LiveFeed;
  link: boolean | null = null;
  version: string | null = null;

  constructor(client: LiveClient, options: LiveOptions) {
    this.feed = new LiveFeed(
      client,
      (change) => {
        for (const listener of [...this.listeners]) listener.refresh(change);
      },
      {
        ...options,
        onLink: (connected) => {
          this.link = connected;
          for (const listener of [...this.listeners]) listener.onLink?.(connected);
        },
        onVersion: (version) => {
          this.version = version;
          for (const listener of [...this.listeners]) listener.onVersion?.(version);
        },
      },
    );
  }
}

const hubs = new WeakMap<object, Hub>();

/**
 * Listens to the client's shared feed; answers the call that stops listening.
 * The feed's timing options are the first listener's (every call site uses the
 * defaults); a later listener is told the link as it stands.
 */
export function listen(client: LiveClient, listener: Listener, options: LiveOptions = {}): () => void {
  let hub = hubs.get(client);
  if (hub === undefined) {
    hub = new Hub(client, options);
    hubs.set(client, hub);
  }
  const shared = hub;
  shared.listeners.add(listener);
  if (shared.link !== null) listener.onLink?.(shared.link);
  if (shared.version !== null) listener.onVersion?.(shared.version);
  shared.feed.start();
  return () => {
    shared.listeners.delete(listener);
    if (shared.listeners.size === 0) {
      shared.feed.stop();
      shared.link = null;
      if (hubs.get(client) === shared) hubs.delete(client);
    }
  };
}

/** Tells the client's shared feed the sequence a screen has read. */
export function seedFeed(client: LiveClient, seq: number): void {
  hubs.get(client)?.feed.seed(seq);
}

/**
 * Calls `refresh` whenever the service says the run changed, with the notice
 * (a screen that only redraws ignores it; the toasts read its events).
 *
 * The callbacks are kept in a ref, so a screen that rebuilds its loader every
 * render does not resubscribe every render; the subscription lives as long as
 * the `client` does, and every screen of the page shares one socket.
 */
export function useLiveRefresh(
  client: Pick<ApiClient, "connect" | "changes">,
  refresh: (change: ChangeDto) => void,
  options: LiveOptions = {},
): { seed: (seq: number) => void } {
  const seeded = useRef(0);
  const latest = useRef({ refresh, options });
  latest.current = { refresh, options };

  useEffect(() => {
    const stop = listen(
      client,
      {
        refresh: (change) => latest.current.refresh(change),
        onLink: (connected) => latest.current.options.onLink?.(connected),
        onVersion: (version) => latest.current.options.onVersion?.(version),
      },
      options,
    );
    seedFeed(client, seeded.current);
    return stop;
    // The options are a literal at every call site, so they are read once: a
    // feed restarted on every render would be a socket per render.
  }, [client]);

  return useRef({
    seed: (seq: number) => {
      seeded.current = Math.max(seeded.current, seq);
      seedFeed(client, seq);
    },
  }).current;
}
