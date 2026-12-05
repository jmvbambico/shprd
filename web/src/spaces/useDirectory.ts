// The sidebar's data: the repositories, and every repository's agents and needs.
//
// `/api/ws` is scoped to one repository, so the other spaces are polled, with
// `?since=` (a `304` while nothing moved), and the polling pauses while the tab
// is hidden and reads once when it comes back.

import { useEffect, useState } from "react";

import type { ApiClient } from "../api/client";
import type { LiveAgentsDto, RepoDto } from "../gen";

/** How often the other spaces are read while the tab is shown, ms. */
export const POLL_MS = 5_000;

/** What the sidebar holds. */
export interface Directory {
  /** Every repository; empty until the first answer. */
  repos: RepoDto[];
  /** True once `repos()` answered (an empty list then means no spaces). */
  reposRead: boolean;
  /** True when `repos()` failed (a service without the route): the page works on its one space. */
  reposFailed: boolean;
  /** The last live read; `null` before the first answer. */
  live: LiveAgentsDto | null;
}

/** True when the tab is in the background. */
function hidden(): boolean {
  return typeof document !== "undefined" && document.visibilityState === "hidden";
}

/** Follows every space for as long as the caller is mounted. */
export function useDirectory(client: ApiClient, pollMs = POLL_MS): Directory {
  const [repos, setRepos] = useState<RepoDto[]>([]);
  const [reposRead, setReposRead] = useState(false);
  const [reposFailed, setReposFailed] = useState(false);
  const [live, setLive] = useState<LiveAgentsDto | null>(null);

  useEffect(() => {
    let alive = true;
    let held: LiveAgentsDto | null = null;
    let busy = false;

    const read = async () => {
      if (busy || hidden()) {
        return;
      }
      busy = true;
      try {
        const answer = await client.liveAgents(held?.version ?? null);
        if (alive && answer !== null) {
          held = answer;
          setLive(answer);
        }
      } catch {
        // The last answer stays; a space it cannot vouch for reads "not checked".
      } finally {
        busy = false;
      }
    };
    const readRepos = async () => {
      try {
        const answer = await client.repos();
        if (alive) {
          setRepos(answer.repos);
          setReposRead(true);
          setReposFailed(false);
        }
      } catch {
        // A service without the route: the page keeps working on its one space.
        if (alive) {
          setReposFailed(true);
        }
      }
    };

    void readRepos();
    void read();
    const timer = setInterval(() => void read(), pollMs);
    const onVisible = () => {
      if (!hidden()) {
        void readRepos();
        void read();
      }
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      alive = false;
      clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [client, pollMs]);

  return { repos, reposRead, reposFailed, live };
}

/** How often the tunnel is asked about while the tab is shown, ms. */
export const TUNNEL_POLL_MS = 30_000;

/** Whether the public tunnel is on, for the status row's "Tunnel on". */
export function useTunnelOn(client: ApiClient, pollMs = TUNNEL_POLL_MS): boolean {
  const [on, setOn] = useState(false);
  useEffect(() => {
    let alive = true;
    const read = () => {
      if (hidden()) {
        return;
      }
      client
        .tunnels()
        .then((status) => {
          if (alive) {
            setOn(status.on);
          }
        })
        .catch(() => undefined);
    };
    read();
    const timer = setInterval(read, pollMs);
    document.addEventListener("visibilitychange", read);
    return () => {
      alive = false;
      clearInterval(timer);
      document.removeEventListener("visibilitychange", read);
    };
  }, [client, pollMs]);
  return on;
}
