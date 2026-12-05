// The left of the desktop window: the shprd mark, the Spaces list (every
// repository, the open one with its task tree), the Agents list across every
// space, and Settings and Sign out. On a tablet the same data is a narrow rail of
// space initials with a dot where a space needs the person.

import type { TaskDto } from "../gen";
import iconUrl from "../assets/shprd-icon.png";
import { AGENT_STATE_WORD, age, type AgentRow, type SpaceRow } from "../spaces/directory";
import { Glyph } from "../tasks/Glyph";
import { look, progressOf, ref } from "../tasks/board";

/** What the sidebar and the rail are drawn from. */
export interface SidebarProps {
  /** Every space, in the order the service lists them. */
  spaces: SpaceRow[];
  /** True once the list was read: an empty list is then "no spaces", not "loading". */
  spacesRead: boolean;
  /** The open space's repo id. */
  open: string | null;
  /** The open space's tasks, for its tree (the ones still going). */
  tasks: readonly TaskDto[];
  /** Every agent of every checked space. */
  agents: AgentRow[];
  /** Names of the spaces whose agents were not read. */
  unchecked: string[];
  /** False until the first read of every space. */
  agentsRead: boolean;
  /** Opens (switches to) a space. */
  onSpace: (repo: string) => void;
  /** Opens a task of the open space. */
  onTask: (id: string) => void;
  /** Opens an agent: its task in its space, or the space's coordinator. */
  onAgent: (row: AgentRow) => void;
  /** Opens Settings. */
  onSettings: () => void;
  /** Signs out. */
  onSignOut: () => void;
}

/** The shprd mark. */
export function Mark({ size = 22 }: { size?: number }) {
  return <img className="brand-icon" src={iconUrl} width={size} height={size} alt="" />;
}

/** The needs-you count badge of a space, or "not checked". */
function Needs({ row, open, openNeeds }: { row: SpaceRow; open: boolean; openNeeds: number | null }) {
  if (!row.checked && !open) {
    return (
      <span className="space-unchecked" title="Not checked">
        not checked
      </span>
    );
  }
  const count = open && openNeeds !== null ? openNeeds : row.needs;
  return count ? (
    <span className="badge tone-amber" aria-label={`${count} need you`}>
      {count}
    </span>
  ) : null;
}

/** The wide sidebar. */
export function Sidebar(props: SidebarProps & { openNeeds: number | null }) {
  const { spaces, open, tasks, agents, unchecked, openNeeds } = props;
  const going = tasks.filter((task) => task.derived.status !== "done");
  return (
    <nav className="sidebar" aria-label="Spaces and agents">
      <div className="side-brand">
        <Mark />
        <span className="brand-word">shprd</span>
      </div>

      <div className="side-scroll">
        <h2 className="side-head">Spaces</h2>
        {spaces.length === 0 ? (
          <p className="side-empty">
            {props.spacesRead ? "Spaces are added from the desktop app." : "Reading spaces…"}
          </p>
        ) : (
          <ul className="space-list">
            {spaces.map((row) => {
              const isOpen = row.repo === open;
              return (
                <li key={row.repo}>
                  <button
                    type="button"
                    className="space-row"
                    aria-current={isOpen ? "true" : undefined}
                    onClick={() => props.onSpace(row.repo)}
                  >
                    <span className="space-dot" style={{ background: row.colour }} aria-hidden="true" />
                    <span className="space-name">{row.name}</span>
                    {row.branch ? <span className="space-branch">⎇ {row.branch}</span> : null}
                    <Needs row={row} open={isOpen} openNeeds={openNeeds} />
                  </button>
                  {isOpen && going.length > 0 ? (
                    <ul className="tree" aria-label={`${row.name} tasks`}>
                      {going.map((task) => {
                        const status = look(task);
                        return (
                          <li key={task.id}>
                            <button type="button" className="tree-row" onClick={() => props.onTask(task.id)}>
                              <span className={`tone-${status.tone}`}>
                                <Glyph shape={status.glyph} tone={status.tone} progress={progressOf(task)} />
                              </span>
                              <b className="tree-id">{ref(task.id)}</b>
                              <span className="tree-title">{task.title}</span>
                            </button>
                          </li>
                        );
                      })}
                    </ul>
                  ) : null}
                </li>
              );
            })}
          </ul>
        )}

        <h2 className="side-head">
          Agents{props.agentsRead ? ` · ${agents.length}` : ""}
        </h2>
        {!props.agentsRead ? (
          <p className="side-empty">Not checked yet.</p>
        ) : agents.length === 0 && unchecked.length === 0 ? (
          <p className="side-empty">No agents running.</p>
        ) : (
          <ul className="agent-list">
            {agents.map((row) => (
              <li key={row.key}>
                <button type="button" className="agent-row" onClick={() => props.onAgent(row)}>
                  <span className={`agent-state state-${row.state}`} aria-hidden="true" />
                  <span className="agent-text">
                    <span className="agent-line">
                      {row.task ? <b>{ref(row.task)} </b> : null}
                      {row.title}
                    </span>
                    <span className="agent-role">{row.role}</span>
                    <span className="agent-role">
                      {row.space} · {AGENT_STATE_WORD[row.state]}
                      {age(row.sinceMs) ? ` · ${age(row.sinceMs)}` : ""}
                    </span>
                  </span>
                </button>
              </li>
            ))}
          </ul>
        )}
        {props.agentsRead && unchecked.length > 0 ? (
          <p className="side-empty" role="status">
            Not checked: {unchecked.join(", ")}.
          </p>
        ) : null}
      </div>

      <div className="side-foot">
        <button type="button" className="quiet" onClick={props.onSettings}>
          Settings
        </button>
        <button type="button" className="quiet" onClick={props.onSignOut}>
          Sign out
        </button>
      </div>
    </nav>
  );
}

/** The narrow rail a tablet gets: space initials, a dot where one needs the person. */
export function Rail({ spaces, open, openNeeds, onSpace, onSettings, onSignOut }: SidebarProps & { openNeeds: number | null }) {
  return (
    <nav className="rail-narrow" aria-label="Spaces">
      <Mark size={26} />
      <ul className="rail-spaces">
        {spaces.map((row) => {
          const isOpen = row.repo === open;
          const count = isOpen && openNeeds !== null ? openNeeds : row.needs;
          return (
            <li key={row.repo}>
              <button
                type="button"
                className="rail-space"
                style={{ background: row.colour }}
                aria-label={row.checked || isOpen ? row.name : `${row.name}, not checked`}
                aria-current={isOpen ? "true" : undefined}
                title={`${row.name}${row.branch ? ` · ${row.branch}` : ""}`}
                onClick={() => onSpace(row.repo)}
              >
                {row.initial}
                {count ? <span className="rail-dot" aria-hidden="true" /> : null}
                {!row.checked && !isOpen ? <span className="rail-unchecked" aria-hidden="true" /> : null}
              </button>
            </li>
          );
        })}
      </ul>
      <div className="rail-foot">
        <button type="button" className="quiet" aria-label="Settings" onClick={onSettings}>
          ⚙
        </button>
        <button type="button" className="quiet" aria-label="Sign out" onClick={onSignOut}>
          ⎋
        </button>
      </div>
    </nav>
  );
}
