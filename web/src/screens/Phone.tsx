// The phone's own pieces: the space picker (the top bar's title and its bottom
// sheet), the needs-you strip pinned on Tasks, the Agents tab, the More tab and
// the four-tab bottom nav.

import { AGENT_STATE_WORD, age, type AgentRow, type SpaceRow } from "../spaces/directory";
import { ref } from "../tasks/board";

/** The four bottom tabs. */
export const PHONE_TABS = ["tasks", "agents", "chat", "more"] as const;

/** One phone tab. */
export type PhoneTab = (typeof PHONE_TABS)[number];

const TAB_LABEL: Record<PhoneTab, string> = { tasks: "Tasks", agents: "Agents", chat: "Chat", more: "More" };
const TAB_ICON: Record<PhoneTab, string> = { tasks: "☑", agents: "◉", chat: "💬", more: "⋯" };

/** The bottom nav; Tasks carries the needs-you total, Agents the working count. */
export function PhoneNav({
  tab,
  onTab,
  needs,
  working,
}: {
  tab: PhoneTab;
  onTab: (tab: PhoneTab) => void;
  needs: number;
  working: number;
}) {
  const badge = (name: PhoneTab): number => (name === "tasks" ? needs : name === "agents" ? working : 0);
  return (
    <div className="phone-nav">
      {PHONE_TABS.map((name) => {
        const count = badge(name);
        return (
          <button
            key={name}
            type="button"
            className="phone-tab"
            aria-current={name === tab ? "page" : undefined}
            onClick={() => onTab(name)}
          >
            <span className="phone-tab-ico" aria-hidden="true">
              {TAB_ICON[name]}
              {count > 0 ? (
                <span
                  className="phone-tab-badge"
                  data-tone={name === "agents" ? "accent" : "amber"}
                  aria-label={`${count} ${name === "agents" ? "working" : "need you"}`}
                >
                  {count}
                </span>
              ) : null}
            </span>
            {TAB_LABEL[name]}
          </button>
        );
      })}
    </div>
  );
}

/** The top bar's title: `<space> ▾` with the branch under it. */
export function SpaceTitle({ name, branch, onOpen }: { name: string; branch: string; onOpen: () => void }) {
  return (
    <button type="button" className="phone-title" aria-haspopup="dialog" aria-label={`Space: ${name || "shprd"}. Change space`} onClick={onOpen}>
      <b>{name || "shprd"} ▾</b>
      {branch ? <small>⎇ {branch}</small> : null}
    </button>
  );
}

/** The bottom sheet that lists every space. */
export function SpacePicker({
  spaces,
  open,
  needsOf,
  onPick,
  onClose,
}: {
  spaces: SpaceRow[];
  open: string | null;
  /** What waits on the person in a space. */
  needsOf: (row: SpaceRow) => number | null;
  onPick: (repo: string) => void;
  onClose: () => void;
}) {
  return (
    <div
      className="picker-backdrop"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) {
          onClose();
        }
      }}
    >
      <section className="picker" role="dialog" aria-modal="true" aria-label="Spaces">
        <div className="picker-grab" aria-hidden="true" />
        <h2>Spaces</h2>
        {spaces.map((row) => {
          const isOpen = row.repo === open;
          const needs = needsOf(row);
          return (
            <button
              key={row.repo}
              type="button"
              className="picker-row"
              aria-current={isOpen ? "true" : undefined}
              onClick={() => onPick(row.repo)}
            >
              <span className="space-dot" style={{ background: row.colour }} aria-hidden="true" />
              <span className="space-name">{row.name}</span>
              <span className="space-branch">
                {row.branch ? `⎇ ${row.branch}` : ""}
                {row.working ? ` · ${row.working} working` : ""}
                {!row.checked && !isOpen ? " · not checked" : ""}
              </span>
              {needs ? (
                <span className="badge tone-amber" aria-label={`${needs} need you`}>
                  {needs}
                </span>
              ) : null}
            </button>
          );
        })}
        <p className="picker-note">Spaces are added from the desktop app.</p>
      </section>
    </div>
  );
}

/** The strip pinned at the top of Tasks: what needs you here, and in other spaces. */
export function NeedsStrip({
  count,
  reviewTask,
  others,
  onReview,
  onOthers,
}: {
  count: number;
  /** The task whose Review the strip offers; `null` when none is ready. */
  reviewTask: string | null;
  /** Needs-you across the other spaces. */
  others: number;
  onReview: (task: string) => void;
  onOthers: () => void;
}) {
  if (count === 0 && others === 0) {
    return null;
  }
  return (
    <div className="needs-strip" data-testid="needs-strip">
      {count > 0 ? (
        <div className="needs-strip-main">
          <b>{count} needs you</b>
          {reviewTask !== null ? <span>· Review {ref(reviewTask)}</span> : <span />}
          {reviewTask !== null ? (
            <button type="button" className="primary-button" onClick={() => onReview(reviewTask)}>
              Review
            </button>
          ) : null}
        </div>
      ) : null}
      {others > 0 ? (
        <button type="button" className="needs-strip-other" onClick={onOthers}>
          and {others} in other spaces ›
        </button>
      ) : null}
    </div>
  );
}

/** The Agents tab: every live agent across spaces, grouped by space. */
export function AgentsTab({
  agents,
  unchecked,
  read,
  onAgent,
}: {
  agents: AgentRow[];
  unchecked: string[];
  read: boolean;
  onAgent: (row: AgentRow) => void;
}) {
  const groups: { repo: string; space: string; rows: AgentRow[] }[] = [];
  for (const row of agents) {
    let group = groups.find((entry) => entry.repo === row.repo);
    if (!group) {
      group = { repo: row.repo, space: row.space, rows: [] };
      groups.push(group);
    }
    group.rows.push(row);
  }
  return (
    <div className="phone-page" aria-label="Agents">
      <h1 className="visually-hidden">Agents</h1>
      {!read ? <p className="side-empty">Not checked yet.</p> : null}
      {read && agents.length === 0 ? <p className="side-empty">No agents running.</p> : null}
      {groups.map((group) => (
        <section key={group.repo} aria-label={group.space}>
          <h2>{group.space}</h2>
          <ul className="agent-list">
            {group.rows.map((row) => (
              <li key={row.key}>
                <button type="button" className="agent-row" onClick={() => onAgent(row)}>
                  <span className={`agent-state state-${row.state}`} aria-hidden="true" />
                  <span className="agent-text">
                    <span className="agent-line">
                      {row.task ? <b>{ref(row.task)} </b> : null}
                      {row.title}
                    </span>
                    <span className="agent-role">{row.role}</span>
                    <span className="agent-role">
                      {AGENT_STATE_WORD[row.state]}
                      {age(row.sinceMs) ? ` · ${age(row.sinceMs)}` : ""}
                    </span>
                  </span>
                </button>
              </li>
            ))}
          </ul>
        </section>
      ))}
      {read && unchecked.length > 0 ? (
        <p className="side-empty" role="status">
          Not checked: {unchecked.join(", ")}.
        </p>
      ) : null}
    </div>
  );
}

/** The More tab: Settings and Sign out. */
export function MoreTab({ onSettings, onSignOut }: { onSettings: () => void; onSignOut: () => void }) {
  return (
    <div className="phone-more" aria-label="More">
      <h1 className="visually-hidden">More</h1>
      <button type="button" className="quiet" onClick={onSettings}>
        Settings
      </button>
      <button type="button" className="quiet" onClick={onSignOut}>
        Sign out
      </button>
    </div>
  );
}
