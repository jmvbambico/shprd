// The app shell: one column on a phone, two on a tablet, three on a desktop.
//
// Every screen is real: the shell owns the navigation, the open thread and the
// dialogs over them.

import { useCallback, useEffect, useMemo, useState } from "react";

import type { ApiClient } from "../api/client";
import type { Screen } from "../layout/layout";
import { useLayout } from "../layout/useLayout";
import { AgentScreen } from "../agent/AgentScreen";
import { ProgramIcon } from "../ProgramIcon";
import { COORDINATOR } from "../agent/chatModel";
import { roleTitle } from "../roles";
import { GraphScreen } from "../graph/GraphScreen";
import { SettingsDialog } from "../settings/SettingsDialog";
import { AcceptDialog } from "../tasks/AcceptDialog";
import { canReview } from "../tasks/accept";
import { attempt, counts, needsYou, ref, taskById } from "../tasks/board";
import { agentRows, readyForYou, repoFromAddress, spaceRows, type AgentRow } from "../spaces/directory";
import { useDirectory, useTunnelOn, type Directory } from "../spaces/useDirectory";
import { Mark, Rail, Sidebar } from "./Sidebar";
import { useGrouped } from "../spaces/AgentList";
import { AgentsTab, MoreTab, NeedsStrip, PhoneNav, SpacePicker, SpaceTitle, type PhoneTab } from "./Phone";
import type { Layout } from "../layout/layout";
import { TaskThread } from "../tasks/TaskThread";
import { TasksScreen } from "../tasks/TasksScreen";
import type { Toast } from "../tasks/toasts";
import { ToastStack } from "../tasks/ToastStack";
import { useBoard } from "../tasks/useBoard";
import { Login } from "./Login";

/** What the shell needs from the app above it. */
export interface ShellProps {
  /** The one client every screen calls. */
  client: ApiClient;
  /** True while the service wants a fresh password for a destructive action. */
  reauth: boolean;
  /** Dismisses the re-authenticate dialog. */
  onReauthClose: () => void;
  /** The person signed out (or their session ended). */
  onSignedOut: () => void;
}

/** What the open space gets from the frame above it. */
interface SpaceProps extends ShellProps {
  layout: Layout;
  directory: Directory;
  tunnelOn: boolean;
  /** The repo id the page was switched to; null until the person switches. */
  repo: string | null;
  /** A task (or the coordinator, with `null`) to open once this space is up. */
  pending: { task: string | null; n: number } | null;
  /** Switches to another space, opening `task` there when given. */
  onSwitch: (repo: string, task: string | null) => void;
}

/** Forgets the per-space choices kept in the browser (the task list's filter). */
function forgetSpaceChoices(): void {
  try {
    globalThis.localStorage?.removeItem("tasks.filter");
  } catch {
    // No storage: nothing was kept.
  }
}

/**
 * The signed-in frame.
 *
 * It owns what is shared by every space (the list of spaces, the other spaces'
 * agents, the tunnel) and the one choice that scopes the page: which space is
 * open. The space itself is keyed on that choice, so a switch drops its open
 * thread, filter, chat and board with it, and an Accept can never land on the
 * wrong repository.
 */
export function Shell(props: ShellProps) {
  const { client } = props;
  const layout = useLayout();
  const directory = useDirectory(client);
  const tunnelOn = useTunnelOn(client);
  const [repo, setRepo] = useState<string | null>(null);
  const [pending, setPending] = useState<SpaceProps["pending"]>(null);
  // The address names a space (`?repo=`): the page opens on it at once. When it
  // names none, the first space the service lists is opened (and written to the
  // address), so the first read already carries a repository instead of being
  // refused with "name one".
  const addressed = globalThis.location?.search.includes("repo=") === true;
  useEffect(() => {
    if (repo !== null || addressed || !directory.reposRead) {
      return;
    }
    const first = directory.repos[0]?.id;
    if (first !== undefined) {
      client.useRepo(first);
      setRepo(first);
    }
  }, [repo, addressed, directory.reposRead, directory.repos, client]);
  const named = useMemo(
    () => repo ?? repoFromAddress(directory.repos, globalThis.location?.search ?? ""),
    [repo, directory.repos],
  );
  const onSwitch = useCallback(
    (next: string, task: string | null) => {
      client.useRepo(next);
      forgetSpaceChoices();
      setPending({ task, n: Date.now() });
      setRepo(next);
    },
    [client],
  );
  // Until the first space is known there is nothing to read; a service without
  // the list (or with no spaces) is read as it always was.
  const waiting = repo === null && !addressed && !directory.reposFailed && !(directory.reposRead && directory.repos.length === 0);
  if (waiting) {
    return (
      <main className="boot" aria-busy="true">
        <span className="brand-mark" aria-hidden="true" />
        <p className="boot-word" role="status">
          Reading spaces…
        </p>
      </main>
    );
  }
  return (
    <Space
      key={repo ?? ""}
      {...props}
      layout={layout}
      directory={directory}
      tunnelOn={tunnelOn}
      repo={named}
      pending={pending}
      onSwitch={onSwitch}
    />
  );
}

/** One space: its board, its thread, its dialogs. */
function Space({ client, reauth, onReauthClose, onSignedOut, layout, directory, tunnelOn, repo, pending, onSwitch }: SpaceProps) {
  const [selected, setSelected] = useState<Screen>("tasks");
  // Settings is a dialog over the app, not a place the board moves to: the screen
  // under it stays as it was, and closing it goes back there.
  const [under, setUnder] = useState<Screen>("tasks");
  // The space the Chat and Terminal screens show: one choice for both, as a
  // pane's Chat │ Terminal switch is one pane.
  const [agentSpace, setAgentSpace] = useState<string>(COORDINATOR);
  const settingsOpen = selected === "settings";
  const board = useBoard(client);
  // The wide layouts: the tabs the person opened beside the coordinator's, the
  // panel's view, the Chat │ Terminal switch, and the tablet's drawer.
  const [tabs, setTabs] = useState<string[]>([]);
  const [panel, setPanel] = useState<"tasks" | "graph">("tasks");
  const [agentView, setAgentView] = useState<"chat" | "terminal">("chat");
  const [drawer, setDrawer] = useState(false);
  const [grouped, toggleGrouped] = useGrouped();
  // The phone: which bottom tab is up, and whether the space picker is open.
  const [tab, setTab] = useState<PhoneTab>("tasks");
  const [picking, setPicking] = useState(false);
  // The task whose thread is open, and the one whose Accept card is.
  const [thread, setThread] = useState<string | null>(null);
  const [accepting, setAccepting] = useState<string | null>(null);
  // Whether the card opens on its Drop step: a row's Drop goes straight there.
  const [dropFirst, setDropFirst] = useState(false);
  // Counts the passwords entered again, for a row verb that waits to be re-sent.
  const [reauthed, setReauthed] = useState(0);
  // Counts the times the password prompt was dismissed: a verb it was asked for is dropped.
  const [reauthCancelled, setReauthCancelled] = useState(0);
  const cancelReauth = useCallback(() => {
    setReauthCancelled((count) => count + 1);
    client.dismissReauth();
    onReauthClose();
  }, [client, onReauthClose]);
  const review = (id: string) => {
    setDropFirst(false);
    setAccepting(id);
  };
  const dropTask = (id: string) => {
    setDropFirst(true);
    setAccepting(id);
  };
  // The Accept card asks for the password itself, in its footer; the app's own
  // prompt is for every other refused action.
  useEffect(() => {
    if (reauth && accepting !== null) {
      cancelReauth();
    }
  }, [reauth, accepting, cancelReauth]);

  // Escape closes the password prompt, and only it: the dialog under it keeps its
  // pending verb instead of closing with it.
  useEffect(() => {
    if (!reauth) {
      return;
    }
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        event.preventDefault();
        cancelReauth();
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [reauth, cancelReauth]);

  function setScreen(next: Screen) {
    if (next === "settings") {
      if (selected !== "settings") {
        setUnder(selected);
      }
    }
    setSelected(next);
  }

  const openThread = useCallback((id: string) => {
    setSelected("tasks");
    setTab("tasks");
    setThread(id);
    setTabs((list) => (list.includes(id) ? list : [...list, id]));
    setAgentSpace(id);
    setPanel("tasks");
  }, []);
  // The coordinator's tab: its chat, and no thread open beside it.
  const openCoordinatorTab = useCallback(() => {
    setAgentSpace(COORDINATOR);
    setThread(null);
    setSelected("chat");
    setTab("chat");
  }, []);
  const closeTab = (id: string) => {
    setTabs((list) => list.filter((entry) => entry !== id));
    if (agentSpace === id) {
      setAgentSpace(COORDINATOR);
    }
    if (thread === id) {
      setThread(null);
    }
  };
  // A task (or the coordinator) another space's Agents row asked for.
  useEffect(() => {
    if (pending === null) {
      return;
    }
    if (pending.task === null) {
      return;
    }
    if (pending.task === COORDINATOR) {
      openCoordinatorTab();
      return;
    }
    openThread(pending.task);
  }, [pending, openThread, openCoordinatorTab]);

  // A tap on a toast: the card for a task ready to review, the thread for one
  // that needs the person, the list for anything else.
  function openToast(toast: Toast) {
    const task = taskById(board.state, toast.task);
    if (task && canReview(task)) {
      openThread(task.id);
      setDropFirst(false);
      setAccepting(task.id);
    } else if (task && toast.level === "warning") {
      openThread(task.id);
    } else {
      setSelected("tasks");
      setThread(null);
    }
  }

  function signOut() {
    void client.logout().catch(() => {
      // A failed logout still means this page shows the login screen; the
      // service's session is revoked by expiry or by `shprd web sessions`.
    });
    onSignedOut();
  }

  // --- what the wide layouts draw ---------------------------------------
  const spaces = useMemo(() => spaceRows(directory.repos, directory.live), [directory.repos, directory.live]);
  const phoneProgram = (board.state?.live_agents ?? []).find((entry) => entry.role === "coordinator")?.program ?? null;
  const others = useMemo(() => agentRows(directory.repos, directory.live), [directory.repos, directory.live]);
  // The open space: the one named, else the one whose folder this board is of.
  const open =
    (repo !== null && spaces.some((row) => row.repo === repo) ? repo : null) ??
    directory.repos.find((entry) => entry.root === board.state?.run?.repo)?.id ??
    spaces[0]?.repo ??
    null;
  const openRow = spaces.find((row) => row.repo === open) ?? null;
  const spaceName = openRow?.name ?? "";
  const openNeeds = board.state === null ? null : needsYou(board.state).count;
  const going = board.state?.tasks ?? [];
  const sidebar = {
    spaces,
    spacesRead: directory.reposRead,
    open,
    tasks: going,
    agents: others.rows,
    unchecked: others.unchecked,
    agentsRead: directory.live !== null,
    grouped,
    onGrouped: toggleGrouped,
    openNeeds,
    onSpace: (next: string) => {
      if (next !== open) {
        onSwitch(next, null);
      }
    },
    onTask: openThread,
    onAgent: (row: AgentRow) => {
      if (row.repo !== open) {
        onSwitch(row.repo, row.task);
      } else if (row.task !== null) {
        openThread(row.task);
      } else {
        openCoordinatorTab();
      }
    },
    onSettings: () => setScreen("settings"),
    onSignOut: signOut,
  };
  // The phone's needs: the open space's own count, the other spaces' from the
  // live read; the Tasks badge is the total.
  const otherNeeds = spaces.reduce(
    (sum, row) => (row.repo === open ? sum : sum + (row.needs ?? 0) + readyForYou(directory.live, row.repo)),
    0,
  );
  // This space: what needs the person, plus what is ready for them to accept.
  const readyMine = needsYou(board.state).items.filter(
    (item) => item.kind === "ready" && item.task !== undefined && taskById(board.state, item.task)?.derived.for_you === true,
  );
  const stripCount = (openNeeds ?? 0) + readyMine.length;
  const needsTotal = (board.state === null ? (openRow?.needs ?? 0) : stripCount) + otherNeeds;
  const workingTotal = others.rows.filter((row) => row.state === "working").length;
  const reviewTask =
    [...needsYou(board.state).items.filter((item) => item.kind !== "ready"), ...readyMine]
      .map((item) => item.task)
      .find((id): id is string => id !== undefined && id !== null && canReview(taskById(board.state, id))) ?? null;

  const dialogs = (
    <>
      {accepting !== null ? (
        <AcceptDialog
          key={accepting}
          client={client}
          board={board}
          taskId={accepting}
          startDropping={dropFirst}
          device={layout}
          space={spaceName}
          onClose={() => {
            setAccepting(null);
            setDropFirst(false);
          }}
        />
      ) : null}

      <ToastStack
        toasts={board.toasts}
        dismissed={board.dismissed}
        onDismiss={board.dismissToast}
        onOpen={openToast}
      />

      {settingsOpen ? (
        <SettingsDialog
          client={client}
          onClose={() => setSelected(under)}
          onSignedOut={onSignedOut}
          board={board.state}
        />
      ) : null}

      {reauth && accepting === null ? (
        <div className="overlay" role="dialog" aria-modal="true" aria-label="Enter your password again">
          <button type="button" className="overlay-cancel" onClick={cancelReauth}>
            Cancel
          </button>
          <Login
            client={client}
            reauth
            onSignedIn={() => {
              onReauthClose();
              setReauthed((count) => count + 1);
            }}
          />
        </div>
      ) : null}
    </>
  );

  if (layout === "phone") {
    const agentTap = (row: AgentRow) => {
      if (row.repo !== open) {
        onSwitch(row.repo, row.task ?? COORDINATOR);
      } else if (row.task !== null) {
        openThread(row.task);
      } else {
        openCoordinatorTab();
      }
    };
    const phoneBranch = openRow?.branch ?? board.state?.spaces?.[0]?.branch ?? "";
    return (
      <div className="shell" data-layout="phone" data-screen={tab === "tasks" ? "tasks" : tab}>
        <header className="topbar">
          <Mark size={26} />
          <SpaceTitle name={spaceName} branch={phoneBranch} onOpen={() => setPicking(true)} />
          <span className="grow" />
          <span className={board.stale ? "svc svc-down" : "svc"} role="status">
            <span className="svc-dot" aria-hidden="true" />
            {board.stale ? "not reachable" : "up"}
          </span>
        </header>

        {board.outdated ? (
          <p className="tasks-stale" role="status" data-testid="outdated">
            shprd was updated while this page was open.{" "}
            <button type="button" className="quiet" onClick={() => globalThis.location.reload()}>
              Reload
            </button>
          </p>
        ) : null}

        <main className="board" aria-label="Screen">
          {tab === "tasks" ? (
            <div className="phone-body">
              <NeedsStrip
                count={stripCount}
                reviewTask={reviewTask}
                others={otherNeeds}
                onReview={review}
                onOthers={() => setPicking(true)}
              />
              <div className="wseg phone-seg" role="group" aria-label="Panel">
                {(["tasks", "graph"] as const).map((name) => (
                  <button key={name} type="button" className="wseg-button" aria-pressed={panel === name} onClick={() => setPanel(name)}>
                    {name === "tasks" ? "Tasks" : "Graph"}
                  </button>
                ))}
              </div>
              {panel === "graph" ? (
                <GraphScreen client={client} board={board} onOpen={openThread} />
              ) : (
                <TasksScreen
                  client={client}
                  board={board}
                  onOpen={openThread}
                  onCoordinator={openCoordinatorTab}
                  onReview={review}
                  onDrop={dropTask}
                  reauthed={reauthed}
                  reauthCancelled={reauthCancelled}
                />
              )}
            </div>
          ) : tab === "agents" ? (
            <AgentsTab agents={others.rows} unchecked={others.unchecked} read={directory.live !== null} grouped={grouped} onGrouped={toggleGrouped} onAgent={agentTap} />
          ) : tab === "chat" ? (
            <div className="phone-body">
              {phoneProgram ? (
                <p className="phone-program" data-testid="phone-program">
                  <ProgramIcon program={phoneProgram} />
                  {phoneProgram}
                </p>
              ) : null}
              <div className="agent-switch phone-seg" role="group" aria-label="View">
                {(["chat", "terminal"] as const).map((name) => (
                  <button
                    key={name}
                    type="button"
                    className="agent-switch-button"
                    aria-pressed={agentView === name}
                    onClick={() => setAgentView(name)}
                  >
                    {name === "chat" ? "Chat" : "Terminal"}
                  </button>
                ))}
              </div>
              <AgentScreen
                client={client}
                view={agentView}
                onView={setAgentView}
                space={COORDINATOR}
                onSpace={setAgentSpace}
                board={board.state}
                asks={board.asks}
                onReload={board.reload}
                onReview={review}
                bare
              />
            </div>
          ) : (
            <MoreTab onSettings={() => setScreen("settings")} onSignOut={signOut} />
          )}
        </main>

        <nav className="tabs" aria-label="Screens">
          <PhoneNav tab={tab} onTab={(next) => { setThread(null); setTab(next); }} needs={needsTotal} working={workingTotal} />
        </nav>

        {/* On a phone a task opens as a full-screen sheet over the board. */}
        {tab === "tasks" && thread !== null ? (
          <div className="thread-sheet" role="dialog" aria-modal="true" aria-label="Task">
            <TaskThread client={client} board={board} taskId={thread} onBack={() => setThread(null)} onReview={review} />
          </div>
        ) : null}

        {picking ? (
          <SpacePicker
            spaces={spaces}
            open={open}
            needsOf={(row) => (row.repo === open && board.state !== null ? stripCount : (row.needs ?? 0) + readyForYou(directory.live, row.repo))}
            onPick={(next) => {
              setPicking(false);
              if (next !== open) {
                onSwitch(next, null);
              }
            }}
            onClose={() => setPicking(false)}
          />
        ) : null}

        {dialogs}
      </div>
    );
  }

  const stateNote = board.state;
  const tally = counts(stateNote);
  const working = going.filter((task) => task.derived.status === "working").length;
  const coordinatorName = roleTitle(board.state?.role_titles, "coordinator");
  const activeTask = agentSpace === COORDINATOR ? null : taskById(board.state, agentSpace);
  const agent = (board.state?.live_agents ?? []).find((entry) =>
    activeTask === null ? entry.role === "coordinator" : entry.task === activeTask.id && entry.role !== "reviewer",
  );
  const programOfTab = (id: string) =>
    (board.state?.live_agents ?? []).find((entry) => entry.task === id && entry.role !== "reviewer")?.program ?? null;
  const coordinatorProgram =
    (board.state?.live_agents ?? []).find((entry) => entry.role === "coordinator")?.program ?? null;
  const folder = board.state?.spaces?.[0]?.folder ?? "";
  const branch = (activeTask ? attempt(activeTask)?.branch : null) ?? board.state?.spaces?.[0]?.branch ?? openRow?.branch ?? "";
  const counted = [
    working > 0 ? `${working} working` : null,
    tally.needs > 0 ? `${tally.needs} ${tally.needs === 1 ? "needs" : "need"} you` : null,
    tally.ready > 0 ? `${tally.ready} ready` : null,
  ].filter((part): part is string => part !== null);
  const panelBody = (
    <>
      <div className="wseg" role="group" aria-label="Panel">
        {(["tasks", "graph"] as const).map((name) => (
          <button key={name} type="button" className="wseg-button" aria-pressed={panel === name} onClick={() => setPanel(name)}>
            {name === "tasks" ? "Tasks" : "Graph"}
          </button>
        ))}
        {layout === "tablet" ? (
          <button type="button" className="quiet wseg-close" aria-label="Close tasks" onClick={() => setDrawer(false)}>
            ×
          </button>
        ) : null}
      </div>
      <div className="panel-body">
        {panel === "graph" ? (
          <GraphScreen client={client} board={board} onOpen={openThread} />
        ) : thread !== null ? (
          <TaskThread client={client} board={board} taskId={thread} onBack={() => setThread(null)} onReview={review} chatInPane />
        ) : (
          <TasksScreen
            client={client}
            board={board}
            onOpen={openThread}
            onCoordinator={openCoordinatorTab}
            onReview={review}
            onDrop={dropTask}
            reauthed={reauthed}
            reauthCancelled={reauthCancelled}
          />
        )}
      </div>
    </>
  );

  return (
    <div className="shell shell-wide" data-layout={layout}>
      {layout === "desktop" ? <Sidebar {...sidebar} /> : <Rail {...sidebar} />}

      <main className="work" aria-label="Workspace">
        {board.outdated ? (
          <p className="tasks-stale" role="status" data-testid="outdated">
            shprd was updated while this page was open.{" "}
            <button type="button" className="quiet" onClick={() => globalThis.location.reload()}>
              Reload
            </button>
          </p>
        ) : null}
        <div className="wtabs" role="tablist" aria-label="Open chats">
          <button
            type="button"
            role="tab"
            className="wtab"
            aria-selected={agentSpace === COORDINATOR}
            onClick={openCoordinatorTab}
          >
            <ProgramIcon program={coordinatorProgram} />
            {coordinatorName}
          </button>
          {tabs.map((id) => (
            <span key={id} className="wtab-wrap">
              <button
                type="button"
                role="tab"
                className="wtab"
                aria-selected={agentSpace === id}
                onClick={() => {
                  setAgentSpace(id);
                  setThread(id);
                  setPanel("tasks");
                }}
              >
                <ProgramIcon program={programOfTab(id)} />
                {ref(id)}
              </button>
              <button type="button" className="wtab-close quiet" aria-label={`Close ${id}`} onClick={() => closeTab(id)}>
                ×
              </button>
            </span>
          ))}
          <span className="grow" />
          {layout === "tablet" ? (
            <button type="button" className="quiet" aria-expanded={drawer} onClick={() => setDrawer((on) => !on)}>
              Tasks ▸
            </button>
          ) : null}
        </div>

        <div className="wsheet" data-layout={layout}>
          <section className="wpane" aria-label="Chat">
            <header className="whead">
              <b className="whead-who">
                {activeTask ? ref(activeTask.id) : spaceName || coordinatorName}
                {agent ? ` · ${agent.program}` : ""}
              </b>
              <span className="whead-where" title={folder}>
                {folder}
                {branch ? ` · ⎇ ${branch}` : ""}
              </span>
              <span className="agent-switch" role="group" aria-label="View">
                {(["chat", "terminal"] as const).map((name) => (
                  <button
                    key={name}
                    type="button"
                    className="agent-switch-button"
                    aria-pressed={agentView === name}
                    onClick={() => setAgentView(name)}
                  >
                    {name === "chat" ? "Chat" : "Terminal"}
                  </button>
                ))}
              </span>
            </header>
            <AgentScreen
              client={client}
              view={agentView}
              onView={setAgentView}
              space={agentSpace}
              onSpace={setAgentSpace}
              board={board.state}
              asks={board.asks}
              onReload={board.reload}
              onReview={review}
              bare
            />
          </section>
          <aside className="wpanel" aria-label="Tasks and graph" data-open={layout === "desktop" || drawer}>
            {panelBody}
          </aside>
        </div>

        <footer className="wstatus">
          <span>
            {spaceName ? `${spaceName}${branch ? " · " : ""}` : ""}
            {branch ? `⎇ ${branch}` : ""}
          </span>
          <span>{counted.length > 0 ? counted.join(" · ") : "Nothing running"}</span>
          <span className="grow" />
          <span className={board.stale ? "svc svc-down" : "svc"} role="status">
            <span className="svc-dot" aria-hidden="true" />
            {board.stale ? "service not reachable" : "service up"}
          </span>
          {tunnelOn ? (
            <button type="button" className="quiet" onClick={() => setScreen("settings")}>
              Tunnel on
            </button>
          ) : null}
        </footer>
      </main>

      {dialogs}
    </div>
  );
}
