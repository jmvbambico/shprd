// The pane header: one copy per terminal pane, drawn by the layout's pane frame.
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `mods/pane-chat/main.js` (the header branch: the program's icon and
//   name, the folder, the agent's status dot, split/zoom/close)
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik
//
// In shprd a pane *is* a task's agent terminal, so the header names the task the
// pane belongs to (`shprd.task` label) and the agent's own state, which is what a
// person checks before they click into it. Herdr hands each copy `props().pane`
// and `props().terminal`; everything else comes from `panes()`.
//
// Right-clicking the header opens the pane's menu — Split right, Split down,
// Zoom, Send back to its parent (a kept sub-agent only), Close pane — which is
// Shepherdr's pane menu (`mods/menu-tasks/main.js:29-52`, ported in
// `lib/menu.js`). It opens at the pointer, at the size its own rows need, so a
// menu is never taller than what is in it.
//
// An agent's pane has Shepherdr's **Chat │ Terminal** switch at the right (M11 U4;
// `mods/pane-chat/main.js` `toChat` / `toTerminal`). Chat puts the `shprd-chat` mod
// in the agent pane's exact spot: it splits beside the pane, labels the agent's
// terminal with the chat's pane (`shprd.chat`), and parks the terminal (it keeps
// running, without a pane) — the park is last, because it removes this pane and
// this header with it. Terminal reverses it. A chat pane's ✕ ends its agent, after
// asking in the header's own words.
//
// The Autopilot switch is not here: shprd has no Autopilot.

import { View, div, svg } from "gpui-kit";
import { h_flex } from "gpui-base";
import { exec, hc, home, openOverlay, panes, props, run, shared, spaces, terminals, theme } from "herdr";

import { everyVisible } from "./lib/visible.js";
import { ASKING_KEY, CHAT_MOD, PARK_LABEL, TERMINAL_KEY, agentLabel, chatLabel, endAgent, isAsking, paneChat } from "./lib/chat.js";
import { gitBranch } from "./lib/client.js";
import { fitHeader } from "./lib/panehead.js";
import { menuHeight, MENU, paneMenu } from "./lib/menu.js";
import { button, iconFile, openNeeds, segmented } from "./lib/panel.js";
import { RADIUS, TEXT, surfaceInk } from "./lib/tokens.js";

/**
 * Runs an app command and answers what it returned (`herdr-app do`): `run` gives
 * nothing back and a swap needs the new pane's id.
 */
async function app(name, args) {
  const r = await exec("herdr-app", [
    "do",
    name,
    ...Object.entries(args).flatMap(([k, v]) => [`--${k}`, typeof v === "string" ? v : JSON.stringify(v)]),
  ]);
  let out = {};
  try {
    out = JSON.parse(r.stdout || "{}");
  } catch {
    out = {};
  }
  if (r.code !== 0 || out.error) throw new Error(out.error || r.stderr.trim() || `${name} failed`);
  return out;
}

export default class Pane extends View {
  init(_props, cx) {
    this.cx = cx;
    this.terminalSeen = shared(TERMINAL_KEY)?.at ?? null;
    /** The asking flags last drawn, so the mark follows the cards without waiting on another event. */
    this.askingSeen = "";
    // The chat asks for its agent's terminal (`shprd.pane.terminal`, from its "Show
    // terminal" button); a header has no command of its own to be called, so it looks.
    everyVisible(cx, 500, (own) => {
      this.takeTerminalRequest(own);
      const flags = String(isAsking(shared(ASKING_KEY), this.askSpace ?? "coordinator"));
      if (flags !== this.askingSeen) {
        this.askingSeen = flags;
        own?.notify?.();
      }
    });
    // The branch follows a checkout: HEAD is read again every 1.5 s, and the
    // header redraws only when it changed.
    everyVisible(cx, 1500, (own) => this.readBranch(own));
  }

  /** Reads the git branch of the folder the header shows (a checkout moves it). */
  async readBranch(own) {
    const folder = this.folder;
    if (!folder) return;
    const branch = await gitBranch(folder).catch(() => null);
    this.gitBranchName = branch;
    this.branchFolder = folder;
    // Redraw whenever what was read differs from what was last drawn.
    if (branch && this.usedBranch !== branch) (own ?? this.cx)?.notify?.();
  }

  /** Switches this pane to Terminal when its chat asked for it. */
  takeTerminalRequest(cx) {
    const want = shared(TERMINAL_KEY);
    if (!want || want.at === this.terminalSeen) return;
    this.terminalSeen = want.at;
    if (Date.now() - want.at > 10_000) return;
    const wired = props();
    const self = panes().find((p) => p.pane === wired?.pane);
    const view = paneChat({ pane: self, terminals: terminals(), spaces: spaces() });
    // Only a pane with an agent parked behind it, in the asked-for space, acts: a
    // task's chat-only pane never takes the coordinator's request.
    if (view.chatMode && view.agent !== null && (view.space ?? "coordinator") === want.space) this.toTerminal(wired.pane, view, cx);
  }

  /** The folder as a person writes it: `~` for home and `~/a/b` under it. */
  short(folder) {
    if (!folder) return "";
    const root = String(home() ?? "").replace(/\/+$/, "");
    if (root && folder === root) return "~";
    return root && folder.startsWith(`${root}/`) ? `~${folder.slice(root.length)}` : folder;
  }

  /**
   * The pane's menu, opened over the header at the pointer.
   *
   * The rows come from `lib/menu.js` and the height is theirs, so the same list
   * is measured here and drawn by `shprd-menu`. *Send back* appears only when
   * the terminal has a parent: a pane that was parked under another one is the
   * only thing that can go back to it.
   */
  menu(wired) {
    const all = terminals();
    const term = all.find((entry) => entry?.address === wired?.terminal);
    const parent = term?.parent ? all.find((entry) => entry?.address === term.parent) : null;
    const rows = paneMenu({
      pane: wired?.pane ?? null,
      sendBack: parent ? { name: parent.name || parent.address, terminal: parent.address } : null,
    });
    if (rows.length === 0) return;
    openOverlay({
      mod: "shprd-menu",
      kind: "popup",
      width: MENU.pane,
      height: menuHeight(rows),
      props: {
        tab: "pane",
        target: { pane: wired?.pane ?? null, terminal: wired?.terminal ?? null },
      },
    });
  }

  /**
   * Terminal → Chat: the chat takes this agent pane's spot.
   *
   * Split beside the agent's pane with the chat mod (props name the space and the
   * terminal), label the terminal with the chat's pane so every window finds its
   * agent, focus the chat, then park the terminal — last, because parking removes
   * this pane and this header.
   */
  toChat(self, view, cx) {
    if (this.busy) return;
    this.busy = true;
    const terminal = self.terminal;
    cx.spawn(async (cx) => {
      try {
        const out = await app("pane.split", {
          direction: "right",
          pane: self.pane,
          mod: CHAT_MOD,
          props: { space: view.space, terminal },
        });
        if (!out.pane) throw new Error("Herdr didn't open the chat");
        await hc(["label", terminal, `${PARK_LABEL}=${chatLabel(out.pane)}`]);
        run("pane.focus", { pane: out.pane });
        await app("terminal.park", { terminal });
      } catch (err) {
        console.error(`shprd-pane: chat did not open: ${err?.message ?? err}`);
      }
      this.busy = false;
      cx.notify();
    });
  }

  /** The Needs you pill: the Tasks pane, at this task's entry. */
  toCard(view) {
    openNeeds(view.space ?? null);
  }

  /**
   * Chat → Terminal: the agent's terminal gets a pane beside the chat, then the
   * chat closes, so the terminal is back in the same spot.
   */
  toTerminal(chat, view, cx) {
    const terminal = view.agent;
    const own = terminal ? panes().find((entry) => entry.terminal === terminal) : null;
    // Not running, or still in a pane of its own: just close the chat.
    if (own && view.taskTab) {
      // A task's tab keeps its chat: the agent already has a pane elsewhere, which is shown.
      run("pane.focus", { pane: own.pane });
      return;
    }
    if (!terminal || own) {
      run("pane.close", { pane: chat });
      if (terminal) hc(["label", terminal, `${PARK_LABEL}=`]);
      if (own) run("pane.focus", { pane: own.pane });
      return;
    }
    if (this.busy) return;
    this.busy = true;
    cx.spawn(async (cx) => {
      try {
        await app("pane.focus", { pane: chat });
        const out = await app("terminal.keep", { terminal, place: "right" });
        await hc(["label", terminal, `${PARK_LABEL}=`]);
        if (out.pane) run("pane.focus", { pane: out.pane });
        await app("pane.close", { pane: chat });
      } catch (err) {
        console.error(`shprd-pane: terminal did not come back: ${err?.message ?? err}`);
      }
      this.busy = false;
      cx.notify();
    });
  }

  /** Shows or hides the end-agent question in the header. */
  ask(on) {
    this.ending = on;
  }

  /**
   * The answer "End agent": the agent's terminal is killed, then the pane goes (a
   * chat pane's agent is the terminal parked under it; a terminal pane's is its own).
   */
  closeAgent(pane, view, self) {
    this.ending = false;
    // A chat-only pane (a task's chat with no agent behind it) closes itself only.
    if (view.chatMode && view.chatOnly) {
      run("pane.close", { pane });
      return;
    }
    const terminal = view.chatMode ? view.agent : self?.terminal;
    if (terminal) run("terminal.kill", { terminal });
    run("pane.close", { pane });
  }

  render(cx) {
    const wired = props();
    const self = panes().find((p) => p.pane === wired?.pane);
    // One surface: the header takes the program's own color (Herdr gives it under
    // an opted-in header) and reads in ink that stays legible on it; with none, the
    // sheet's background.
    const surface = self?.program_background ?? null;
    const t = surface ? surfaceInk(theme(), surface) : theme();
    const view = paneChat({ pane: self, terminals: terminals(), spaces: spaces() });
    // A chat pane wears its agent's header: the same name, folder and state.
    const agent = view.chatMode ? terminals().find((term) => term?.address === view.agent) : null;
    const pane = view.chatMode ? { ...(agent ?? {}), title: agent?.title, cwd: agent?.cwd ?? null } : self;
    const status = (view.chatMode ? agent?.status : (self?.agent?.status ?? self?.status)) ?? "idle";
    const program = view.chatMode ? agent?.program : self?.program;
    // An agent's × asks before it ends the agent; a shell's just closes its pane.
    const isAgent = (view.chatMode && !view.chatOnly) || Boolean(program?.agent);
    // shprd's own agent (a task's, the coordinator) says whose it is, as Shepherdr
    // labels its Assistant, not the program's name.
    const name =
      (isAgent || view.chatMode) && view.space !== null
        ? agentLabel(program?.name)
        : view.chatMode
          ? (agent?.program?.name ?? "Chat")
          : (pane?.title ?? pane?.program?.name ?? "Terminal");
    const asking = isAgent && this.ending === true;
    const id = wired?.pane;
    // The coordinator's chat has no agent pane of its own: it wears its space's folder.
    const spaceFolder = (spaces() ?? []).find((entry) => entry.active)?.folder ?? null;
    const folderPath = pane?.cwd ?? self?.cwd ?? (view.chatMode ? spaceFolder : null);
    if (folderPath !== this.folder) {
      this.folder = folderPath;
      this.readBranch(null);
    }
    const branchName = this.branchFolder === folderPath && this.gitBranchName ? this.gitBranchName : pane?.branch || self?.branch || "";
    this.usedBranch = branchName;
    // The Needs you mark is the question cards' mark: it shows exactly while the
    // chat shows a dialog's cards, and goes with them, answered in the chat or in
    // the terminal (the chat writes `shprd.chat.asking` while they are up).
    this.askSpace = view.space ?? "coordinator";
    const waiting = isAsking(shared(ASKING_KEY), this.askSpace);
    const stateWord = waiting ? "Needs you" : status === "working" ? "Working…" : "";
    const fit = fitHeader({
      width: this.width ?? Infinity,
      name: String(name),
      folder: this.short(folderPath),
      branch: branchName,
      state: stateWord,
      switchWidth: view.canSwitch ? 150 : 0,
    });
    const compact = fit.stateIconOnly;
    return h_flex()
      .id(`pane-head-${id}`)
      .size_full()
      .px(10)
      .gap(8)
      .items_center()
      .when(!surface, (el) => el.bg(t.background))
      .text_size(TEXT.label)
      .text_color(t.muted)
      .on_hover((hovered, own) => {
        this.hovered = hovered;
        if (!hovered) this.ending = false;
        own?.notify?.();
      })
      .on_size_change((size, own) => {
        if (Math.round(size.width) !== this.width) {
          this.width = Math.round(size.width);
          own?.notify?.();
        }
      })
      .on_mouse_down("right", (_event, own) => {
        own?.stop_propagation?.();
        this.menu(wired);
      })
      .child(div().flex_none().whitespace_nowrap().font_medium().text_color(t.foreground).child(name))
      // The folder, then the branch; each is already cut to fit (lib/panehead.js).
      .child(div().flex_none().whitespace_nowrap().text_color(t.dim).child(fit.folder))
      .when(Boolean(fit.branch), (el) => el.child(div().flex_none().whitespace_nowrap().text_color(t.dim).child(fit.branch)))
      .child(div().flex_1())
      // The state in words, at the right with the controls: "Working…" and its
      // spinner, "Needs you" as a pill, nothing at rest.
      .when(status === "working" && !waiting, (el) =>
        el.child(
          h_flex()
            .flex_none()
            .gap(6)
            .items_center()
            .child(svg(iconFile("spinner")).size(12).flex_none().text_color(t.working).spin(900))
            .when(!compact, (inner) => inner.child(div().whitespace_nowrap().child("Working…"))),
        ),
      )
      .when(waiting, (el) =>
        el.child(
          div()
            .id(`pane-needs-${id}`)
            .flex_none()
            .px(6)
            .h(18)
            .flex()
            .items_center()
            .rounded(RADIUS.control)
            .bg(`${t.blocked}26`)
            .text_size(TEXT.id)
            .font_semibold()
            .text_color(t.blocked)
            .cursor_pointer()
            // The pill takes you to what needs you: the chat, scrolled to its card.
            .on_click((_event, own) => {
              own?.stop_propagation?.();
              this.toCard(view);
              own?.notify?.();
            })
            .child(compact ? "!" : "Needs you"),
        ),
      )
      // Ending an agent asks first, in place of the hover buttons.
      .when(asking, (el) =>
        el
          .child(div().flex_none().whitespace_nowrap().text_color(t.foreground).child(endAgent(name).ask))
          .child(
            button(t, `pane-end-no-${id}`, endAgent(name).cancel, {
              kind: "plain",
              onClick: () => this.ask(false),
            }),
          )
          .child(
            button(t, `pane-end-${id}`, endAgent(name).verb, {
              kind: "primary",
              onClick: () => this.closeAgent(id, view, self),
            }),
          ),
      )
      // The buttons show on hover only, and come before the switch so Chat │
      // Terminal never moves.
      .when(this.hovered === true && !asking, (el) =>
        el
          .child(this.action(t, `split-${id}`, "split-right", () => run("pane.split", { direction: "right", pane: id })))
          .child(this.action(t, `down-${id}`, "split-down", () => run("pane.split", { direction: "down", pane: id })))
          .child(this.action(t, `zoom-${id}`, self?.zoomed ? "unzoom" : "zoom", () => run("pane.zoom", { pane: id })))
          .child(
            this.action(t, `close-${id}`, "x", () =>
              isAgent ? this.ask(true) : run("pane.close", { pane: id }),
            ),
          ),
      )
      .when(view.canSwitch, (el) =>
        el.child(
          segmented(
            t,
            `pane-mode-${id}`,
            [
              ["chat", "Chat"],
              ["terminal", "Terminal"],
            ],
            view.chatMode ? "chat" : "terminal",
            (choice, _event, click) => (choice === "chat" ? this.toChat(self, view, click) : this.toTerminal(id, view, click)),
          ),
        ),
      );
  }

  /** One header button: a 24 px box with a 14 px line icon, and the command it runs. */
  action(t, id, name, onClick) {
    return h_flex()
      .id(`pane-${id}`)
      .size(24)
      .flex_none()
      .items_center()
      .justify_center()
      .rounded(RADIUS.control)
      .text_color(t.dim)
      .cursor_pointer()
      .hover((s) => s.bg(t.hover).text_color(t.foreground))
      .on_click((_event, own) => {
        own?.stop_propagation?.();
        onClick();
        own?.notify?.();
      })
      .child(svg(iconFile(name)).size(14));
  }
}
