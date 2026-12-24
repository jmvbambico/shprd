// Fixtures for the tasks screens' tests: a board and the tasks on it. Nothing
// here touches the network or the real HOME.

import type { AskDto, AttemptDto, DerivedStatusDto, SnapshotDto, TaskDto, TaskStatusDto } from "../gen";
import type { Board } from "./useBoard";

/** The stored status each derived word usually goes with. */
const STORED: Record<DerivedStatusDto, TaskStatusDto> = {
  to_do: "queued",
  scheduled: "queued",
  queued: "queued",
  working: "working",
  needs_you: "working",
  ready: "passed",
  merging: "passed",
  done: "integrated",
  unknown: "queued",
};

/** One task, with the fields a test does not care about filled in. */
export function task(
  id: string,
  word: DerivedStatusDto,
  extra: Partial<TaskDto> = {},
): TaskDto {
  const built: TaskDto = {
    id,
    title: `Title of ${id}`,
    status: STORED[word],
    mode: "code",
    derived: { status: word, for_you: true },
    scope: ["crates/x"],
    acceptance: ["it works"],
    tags: [],
    skills: [],
    deps: [],
    attempts: [],
    added_at_ms: 0,
    touched_at_ms: 0,
    accepted_failure: false,
    override_releases: false,
    awaits_accept: false,
    landing_place: null,
    landing_total: null,
    accept_anyway: false,
    spent_findings: [],
    row_action: "review",
    last_status: { message: `says ${id}`, seq: 1 },
    ...extra,
  };
  // The service's rule for `row_action`, unless a test sets it.
  const waits = built.derived.status === "needs_you" || built.derived.for_you || built.awaits_accept;
  return { ...built, row_action: extra.row_action ?? (waits ? "accept" : "review") };
}

/** A finished attempt with a hand-in, a check and a review finding. */
export function attemptWithReport(): AttemptDto {
  return {
    n: 1,
    agent: "claude",
    worktree: "/w/x",
    branch: "feature/x",
    report: {
      status: "completed",
      summary: "Added the board.",
      tests: ["cargo test"],
      checks: [
        { gate: "unit", command: "cargo test --workspace", exit_code: 0, output_tail: "ok\ntest result: ok. 9 passed" },
        { gate: "lint", command: "cargo clippy", exit_code: 1, output_tail: "warning: x" },
      ],
      changed_paths: ["a.rs"],
      skills_used: [],
      proofs: [".shprd/proof/T5-usage.txt"],
    },
    gates: [
      {
        gate: "review",
        passed: true,
        proven: true,
        findings: [
          { severity: "minor", title: "Name is vague", location: "a.rs:3", detail: "Rename it." },
          { severity: "major", title: "Loses a write", detail: "On a crash." },
        ],
      },
    ],
    reviews: [{ reviewer: "codex", degraded: false, screenshots_unseen: false }],
  };
}

/** A snapshot of a run with the given tasks. */
export function snapshot(tasks: TaskDto[], extra: Partial<SnapshotDto> = {}): SnapshotDto {
  return {
    seq: 4,
    run: { id: "r1", repo: "/r", base_branch: "main", integration_branch: "integration/m11" },
    tasks,
    agents: [],
    needs: [],
    asks: [],
    finished: false,
    paused: false,
    spaces: [],
    live_agents: [],
    role_titles: {},
    ...extra,
  };
}

/** A board a screen can be drawn from, with every function a spy-able stub. */
export function board(state: SnapshotDto | null, extra: Partial<Board> = {}): Board {
  return {
    phase: state === null ? "loading" : "ready",
    state,
    asks: { asks: [] },
    error: null,
    stale: false,
    outdated: false,
    updatedAt: null,
    reload: async () => undefined,
    toasts: [],
    dismissed: new Set(),
    dismissToast: () => undefined,
    tell: () => undefined,
    ...extra,
  };
}

/** One open ask. */
export function ask(task_: string, id: string, extra: Partial<AskDto> = {}): AskDto {
  return {
    id,
    task: task_,
    kind: "question",
    text: "Which branch?",
    options: [],
    created_at_ms: 1000,
    ...extra,
  };
}

/** An open coordinator proposal (`shprd agent propose drop`) on `taskId`: SHP-30's card. */
export function proposeDrop(taskId: string, id = "propose-drop-1"): AskDto {
  return {
    id,
    task: taskId,
    kind: "question",
    text: `${taskId}: run \`drop\`?\nreason: stuck`,
    options: ["confirm drop", "leave it"],
    created_at_ms: 1,
  };
}
