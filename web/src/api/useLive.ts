// React's view of the live feed.

import { useEffect, useRef } from "react";

import type { ChangeDto } from "../gen";
import type { ApiClient } from "./client";
import { LiveFeed, type LiveOptions } from "./live";

/**
 * Calls `refresh` whenever the service says the run changed, with the notice
 * (a screen that only redraws ignores it; the toasts read its events).
 *
 * The callback is kept in a ref, so a screen that rebuilds its loader every
 * render does not restart the socket every render; the feed lives as long as the
 * `client` does.
 */
export function useLiveRefresh(
  client: Pick<ApiClient, "connect" | "changes">,
  refresh: (change: ChangeDto) => void,
  options: LiveOptions = {},
): { seed: (seq: number) => void } {
  const feedRef = useRef<LiveFeed | null>(null);
  const seeded = useRef(0);
  const latest = useRef(refresh);
  latest.current = refresh;

  useEffect(() => {
    const feed = new LiveFeed(client, (change) => latest.current(change), options);
    feedRef.current = feed;
    feed.seed(seeded.current);
    feed.start();
    return () => {
      feed.stop();
      feedRef.current = null;
    };
    // The options are a literal at every call site, so they are read once: a
    // feed restarted on every render would be a socket per render.
  }, [client]);

  return useRef({
    seed: (seq: number) => {
      seeded.current = Math.max(seeded.current, seq);
      feedRef.current?.seed(seq);
    },
  }).current;
}
