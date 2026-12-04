// The app shell: one column on a phone, two on a tablet, three on a desktop.
//
// Every screen is real: the shell owns the navigation, the open thread and the
// dialogs over them.

import { useCallback, useEffect, useState } from "react";

import type { ApiClient } from "../api/client";
import { SCREENS, SCREEN_LABEL, type Screen } from "../layout/layout";
import { useLayout } from "../layout/useLayout";
import { AgentScreen } from "../agent/AgentScreen";
import { COORDINATOR } from "../agent/chatModel";
import { roleTitle } from "../roles";
import { GraphScreen } from "../graph/GraphScreen";
import { SettingsDialog } from "../settings/SettingsDialog";
import { AcceptDialog } from "../tasks/AcceptDialog";
import { canReview } from "../tasks/accept";
import { needsYou, ref, taskById } from "../tasks/board";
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

/** The signed-in frame. */
export function Shell({ client, reauth, onReauthClose, onSignedOut }: ShellProps) {
  const layout = useLayout();
  const [selected, setSelected] = useState<Screen>("tasks");
  // Settings is a dialog over the app, not a place the board moves to: the screen
  // under it stays as it was, and closing it goes back there.
  const [under, setUnder] = useState<Screen>("tasks");
  // The space the Chat and Terminal screens show: one choice for both, as a
  // pane's Chat │ Terminal switch is one pane.
  const [agentSpace, setAgentSpace] = useState<string>(COORDINATOR);
  // A run-wide need's card is in the coordinator's chat, whatever space was open.
  const openCoordinator = useCallback(() => {
    setAgentSpace(COORDINATOR);
    setSelected("chat");
  }, []);
  const screen = selected === "settings" ? under : selected;
  const settingsOpen = selected === "settings";
  const board = useBoard(client);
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
    setThread(id);
  }, []);

  // A tap on a toast: the card for a task ready to review, the thread for one
  // that needs the person, the list for anything else.
  function openToast(toast: Toast) {
    const task = taskById(board.state, toast.task);
    if (task && canReview(task)) {
      setSelected("tasks");
      setThread(task.id);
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

  return (
    <div className="shell" data-layout={layout} data-screen={screen}>
      <header className="topbar">
        <span className="brand">
          <span className="brand-mark" aria-hidden="true" />
          <span className="brand-word">shprd</span>
        </span>
        <button className="quiet" type="button" onClick={signOut}>
          Sign out
        </button>
      </header>

      {board.outdated ? (
        <p className="tasks-stale" role="status" data-testid="outdated">
          shprd was updated while this page was open.{" "}
          <button type="button" className="quiet" onClick={() => globalThis.location.reload()}>
            Reload
          </button>
        </p>
      ) : null}

      {layout === "desktop" ? (
        <nav className="rail" aria-label="Screens">
          <ScreenList screen={selected} onScreen={setScreen} />
        </nav>
      ) : null}

      <main className="board" aria-labelledby="screen-heading">
        {screen === "graph" ? (
          <GraphScreen client={client} />
        ) : screen === "chat" || screen === "terminal" ? (
          <AgentScreen
            client={client}
            view={screen}
            onView={setScreen}
            space={agentSpace}
            onSpace={setAgentSpace}
            board={board.state}
            asks={board.asks}
            onReload={board.reload}
            onReview={review}
          />
        ) : screen === "tasks" ? (
          thread !== null && layout !== "phone" ? (
            <TaskThread
              client={client}
              board={board}
              taskId={thread}
              onBack={() => setThread(null)}
              onReview={review}
            />
          ) : (
            <TasksScreen
              client={client}
              board={board}
              onOpen={openThread}
              onCoordinator={openCoordinator}
              onReview={review}
              onDrop={dropTask}
              reauthed={reauthed}
              reauthCancelled={reauthCancelled}
            />
          )
        ) : null}
      </main>

      {layout === "desktop" ? (
        <aside className="side" aria-label="Needs you">
          <section className="card side-card">
            <h2 className="side-title">Needs you</h2>
            <NeedsYou board={board} onOpen={openThread} onChat={openCoordinator} />
          </section>
          <section className="card side-card">
            <h2 className="side-title">Chat</h2>
            <button type="button" className="quiet" onClick={() => setScreen("chat")}>
              Open {roleTitle(board.state?.role_titles, "coordinator")}&rsquo;s chat
            </button>
          </section>
        </aside>
      ) : null}

      {layout === "phone" ? (
        <nav className="tabs" aria-label="Screens">
          <ScreenList screen={selected} onScreen={setScreen} compact />
        </nav>
      ) : null}

      {layout === "tablet" ? (
        <nav className="rail rail-compact" aria-label="Screens">
          <ScreenList screen={selected} onScreen={setScreen} compact />
        </nav>
      ) : null}

      {/* On a phone a task opens as a full-screen sheet over the board. */}
      {screen === "tasks" && thread !== null && layout === "phone" ? (
        <div className="thread-sheet" role="dialog" aria-modal="true" aria-label="Task">
          <TaskThread
            client={client}
            board={board}
            taskId={thread}
            onBack={() => setThread(null)}
            onReview={review}
          />
        </div>
      ) : null}

      {accepting !== null ? (
        <AcceptDialog
          key={accepting}
          client={client}
          board={board}
          taskId={accepting}
          startDropping={dropFirst}
          device={layout}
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
    </div>
  );
}

/** The screen switcher: a sidebar on a desktop, tabs on a phone. */
function ScreenList({
  screen,
  onScreen,
  compact = false,
}: {
  screen: Screen;
  onScreen: (screen: Screen) => void;
  compact?: boolean;
}) {
  return (
    <ul className={compact ? "screen-list compact" : "screen-list"}>
      {SCREENS.map((name) => (
        <li key={name}>
          <button
            type="button"
            className="screen-button"
            aria-current={name === screen ? "page" : undefined}
            onClick={() => onScreen(name)}
          >
            <span className="screen-glyph" aria-hidden="true" />
            <span className="screen-label">{SCREEN_LABEL[name]}</span>
          </button>
        </li>
      ))}
    </ul>
  );
}

/** What waits on the person: the service's one list (`needs_you`), the one the badge counts. */
function NeedsYou({
  board,
  onOpen,
  onChat,
}: {
  board: ReturnType<typeof useBoard>;
  onOpen: (id: string) => void;
  onChat?: () => void;
}) {
  const pr = board.state?.integration_pr ?? null;
  const { items } = needsYou(board.state);
  if (items.length === 0) {
    return <p className="side-note">Nothing needs you right now.</p>;
  }
  return (
    <ul className="needs-list">
      {items.map((item) => {
        const key = `${item.kind}:${item.task ?? item.key}`;
        if (item.kind === "integration_pr") {
          return (
            <li key={key}>
              {pr?.url ? (
                <a href={pr.url} target="_blank" rel="noreferrer">
                  <span className="needs-says">{item.text}</span>
                </a>
              ) : (
                <span className="needs-says">{item.text}</span>
              )}
            </li>
          );
        }
        if (item.task) {
          const id = item.task;
          return (
            <li key={key}>
              <button type="button" onClick={() => onOpen(id)}>
                <span className="mono dim">{ref(id)}</span>
                <span className="needs-says">{item.text}</span>
              </button>
            </li>
          );
        }
        // A run-wide card has no task: its card is in the coordinator's chat.
        return (
          <li key={key}>
            <button type="button" onClick={onChat}>
              <span className="needs-says">{item.text}</span>
            </button>
          </li>
        );
      })}
    </ul>
  );
}
