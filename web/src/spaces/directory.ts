// What the sidebar lists: every space (a repository) and every agent across them.
//
// Pure folds over `GET /api/repos` and `GET /api/live-agents`, so a test needs no
// DOM. A repository whose board was never read (or is the last one, not this
// read's) is "not checked": it never reads as "no agents" or "nothing needs you".

import type { LiveAgentDto, LiveAgentsDto, LiveRepoDto, RepoDto } from "../gen";
import { roleTitle } from "../roles";

/** The avatar marks Herdr paints a space with, by token. */
export const SPACE_COLOURS = [
  "var(--h-mark-3)",
  "var(--h-mark-4)",
  "var(--h-mark-2)",
  "var(--h-mark-1)",
  "var(--h-mark-5)",
  "var(--h-mark-6)",
] as const;

/** One space in the list. */
export interface SpaceRow {
  /** The repository id: the key every `?repo=` takes. */
  repo: string;
  /** What the space is called. */
  name: string;
  /** The branch it is on. */
  branch: string;
  /** What waits on the person; `null` when the space was not checked. */
  needs: number | null;
  /** How many agents are working; `null` when not checked. */
  working: number | null;
  /** False when the answer is missing or the last one: say "not checked". */
  checked: boolean;
  /** The dot's colour. */
  colour: string;
  /** The letter the narrow rail shows. */
  initial: string;
}

/** The first letter of a name, upper-cased; `?` for none. */
export function initialOf(name: string): string {
  const letter = [...name.trim()][0];
  return letter ? letter.toUpperCase() : "?";
}

/** The live answer of one repository, when it has one this read. */
function liveOf(live: LiveAgentsDto | null, repo: string): LiveRepoDto | undefined {
  return live?.repos.find((entry) => entry.repo === repo);
}

/** Every repository as a row, with the counts the live read gave. */
export function spaceRows(repos: readonly RepoDto[], live: LiveAgentsDto | null): SpaceRow[] {
  return repos.map((repo, index) => {
    const entry = liveOf(live, repo.id);
    const view = entry?.view ?? null;
    const checked = view !== null && entry?.stale === false;
    const spaces = view?.spaces ?? [];
    return {
      repo: repo.id,
      name: repo.name || repo.dir,
      branch: repo.branch,
      needs: view === null ? null : spaces.reduce((sum, space) => sum + space.needs_you, 0),
      working: view === null ? null : spaces.reduce((sum, space) => sum + space.working, 0),
      checked,
      colour: SPACE_COLOURS[index % SPACE_COLOURS.length] ?? SPACE_COLOURS[0],
      initial: initialOf(repo.name || repo.dir),
    };
  });
}

/**
 * How many of a space's tasks are ready for the person to accept. The service's
 * `needs_you` count leaves a plain Ready task out (it is a chip of its own), but
 * Review on a phone is exactly that action, so the phone counts it as needs-you.
 */
export function readyForYou(live: LiveAgentsDto | null, repo: string): number {
  const tasks = liveOf(live, repo)?.view?.tasks ?? [];
  return tasks.filter((task) => task.derived.status === "ready" && task.derived.for_you).length;
}

/** One agent in the list. */
export interface AgentRow {
  key: string;
  /** The repository the agent is in. */
  repo: string;
  /** That repository's name. */
  space: string;
  /** The task it works on; `null` for a coordinator. */
  task: string | null;
  /** The task's title, or the space's name for a coordinator. */
  title: string;
  /** `Worker · claude`. */
  role: string;
  /** The program it runs (`claude`), for its icon. */
  program: string;
  state: "working" | "needs_you" | "idle" | "done";
  /** When it entered this state, ms since the epoch. */
  sinceMs: number | undefined;
}

/** The states an agent row shows; anything newer reads as idle. */
function stateOf(agent: LiveAgentDto): AgentRow["state"] {
  return agent.state === "working" || agent.state === "needs_you" || agent.state === "done"
    ? agent.state
    : "idle";
}

/** Every agent of every checked space, working ones first, and the spaces left out. */
export function agentRows(
  repos: readonly RepoDto[],
  live: LiveAgentsDto | null,
): { rows: AgentRow[]; unchecked: string[] } {
  const rows: AgentRow[] = [];
  const unchecked: string[] = [];
  for (const repo of repos) {
    const entry = liveOf(live, repo.id);
    const view = entry?.view ?? null;
    const name = repo.name || repo.dir;
    if (view === null || entry?.stale !== false) {
      unchecked.push(name);
      if (view === null) {
        continue;
      }
    }
    for (const agent of view.live_agents) {
      const state = stateOf(agent);
      if (state === "done") {
        continue;
      }
      const task = agent.task ?? null;
      const title = task === null ? name : (view.tasks.find((candidate) => candidate.id === task)?.title ?? task);
      rows.push({
        key: `${repo.id}:${agent.id}`,
        repo: repo.id,
        space: name,
        task,
        title,
        role: `${roleTitle(view.role_titles, agent.role)} · ${agent.program}`,
        program: agent.program,
        state,
        sinceMs: agent.since_ms,
      });
    }
  }
  const rank = { needs_you: 0, working: 1, idle: 2, done: 3 } as const;
  rows.sort((a, b) => rank[a.state] - rank[b.state]);
  return { rows, unchecked };
}

/** How long since `ms`: `now`, `4m`, `2h`, `3d`; empty when it is unknown. */
export function age(ms: number | undefined, now = Date.now()): string {
  if (ms === undefined || !Number.isFinite(ms)) {
    return "";
  }
  const minutes = Math.floor(Math.max(0, now - ms) / 60_000);
  if (minutes < 1) {
    return "now";
  }
  if (minutes < 60) {
    return `${minutes}m`;
  }
  const hours = Math.floor(minutes / 60);
  return hours < 24 ? `${hours}h` : `${Math.floor(hours / 24)}d`;
}

/** The words an agent state is shown as. */
export const AGENT_STATE_WORD: Record<AgentRow["state"], string> = {
  working: "working",
  needs_you: "needs you",
  idle: "idle",
  done: "done",
};

/** The repository the page's address names (`?repo=`), as a repo id when it is listed. */
export function repoFromAddress(repos: readonly RepoDto[], search: string): string | null {
  const named = new URLSearchParams(search).get("repo");
  if (!named) {
    return null;
  }
  return repos.find((repo) => repo.id === named || repo.dir === named)?.id ?? named;
}
