// The Agents list the sidebar and the phone's Agents tab share, with the desktop's
// "Grouped" toggle: off lists every agent in one list (each row names its space),
// on groups them under their space. Off by default, like the desktop; remembered
// per browser.

import { useCallback, useState } from "react";
import { ref } from "../tasks/board";
import { ProgramIcon } from "../ProgramIcon";
import { AGENT_STATE_WORD, age, type AgentRow } from "./directory";

const KEY = "agents.grouped";

/** Reads the remembered toggle; storage may be missing or throw. */
function loadGrouped(): boolean {
  try {
    return globalThis.localStorage?.getItem(KEY) === "true";
  } catch {
    return false;
  }
}

/** "Grouped" and its setter; the choice is kept in this browser. */
export function useGrouped(): [boolean, () => void] {
  const [grouped, setGrouped] = useState(loadGrouped);
  const toggle = useCallback(() => {
    setGrouped((was) => {
      try {
        globalThis.localStorage?.setItem(KEY, String(!was));
      } catch {
        // It works the same, it just forgets on reload.
      }
      return !was;
    });
  }, []);
  return [grouped, toggle];
}

/** The "Grouped" switch, for the Agents header. */
export function GroupedToggle({ grouped, onToggle }: { grouped: boolean; onToggle: () => void }) {
  return (
    <button type="button" className="grouped-toggle" role="switch" aria-checked={grouped} onClick={onToggle}>
      <span className="grouped-track" aria-hidden="true">
        <span className="grouped-knob" />
      </span>
      Grouped
    </button>
  );
}

/** One agent's row; ungrouped it names its space. */
function Row({ row, withSpace, onAgent }: { row: AgentRow; withSpace: boolean; onAgent: (row: AgentRow) => void }) {
  return (
    <li>
      <button type="button" className="agent-row" onClick={() => onAgent(row)}>
        <span className={`agent-state state-${row.state}`} aria-hidden="true" />
        <ProgramIcon program={row.program} />
        <span className="agent-text">
          <span className="agent-line">
            {row.task ? <b>{ref(row.task)} </b> : null}
            {row.title}
          </span>
          <span className="agent-role">{row.role}</span>
          <span className="agent-role">
            {withSpace ? `${row.space} · ` : ""}
            {AGENT_STATE_WORD[row.state]}
            {age(row.sinceMs) ? ` · ${age(row.sinceMs)}` : ""}
          </span>
        </span>
      </button>
    </li>
  );
}

/** The rows: one list, or one section per space. */
export function AgentRows({
  agents,
  grouped,
  onAgent,
}: {
  agents: AgentRow[];
  grouped: boolean;
  onAgent: (row: AgentRow) => void;
}) {
  if (!grouped) {
    return (
      <ul className="agent-list">
        {agents.map((row) => (
          <Row key={row.key} row={row} withSpace onAgent={onAgent} />
        ))}
      </ul>
    );
  }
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
    <>
      {groups.map((group) => (
        <section key={group.repo} aria-label={group.space} className="agent-group">
          <h3 className="agent-group-head">
            {group.space} · {group.rows.length}
          </h3>
          <ul className="agent-list">
            {group.rows.map((row) => (
              <Row key={row.key} row={row} withSpace={false} onAgent={onAgent} />
            ))}
          </ul>
        </section>
      ))}
    </>
  );
}
