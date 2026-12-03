// The window's context menus: a tab's, the app's own, and a pane's.
//
// They are one mod because they are one surface — the same 236 px popup, the same
// 32 px rows, the same keys — and because the rows are the same data whichever
// way a menu was opened (`lib/menu.js`). Which menu is drawn comes from `props()`:
//
//   { tab: "tab", target: { id, space } }   a tab's menu (right-click a pill)
//   { tab: "pane", target: { pane, terminal } }   a pane's (right-click a header,
//                                          or the app's own `terminal_menu`)
//   { tab: "global" }                     the app's (right-click the bar's empty part)
//
// A copy opened with no props at all (`herdr-app do mod.open shprd-menu`) draws
// the app's menu, so the surface can be looked at on its own.
//
// Ported from Shepherdr's `mods/menu-tasks` (MIT):
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `mods/menu-tasks/main.js` (the rows, ↑↓ Enter Esc, the separators and
//   the selected row), `lib/ui.js` (`menuRow`)
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik
//
// A coordinator tab's menu also has *Edit instructions…* (the Settings window on
// Prompts) and *Switch agent ›*, which turns this popup into the roster's installed
// programs with a *Back* row; a pick writes `roles.coordinator.agent` for this
// repository through the service.
//
// What is shprd's own: *Restart* on a tab restarts the task's attempt through the
// service (`POST /api/action {"action":"task.retry"}`) rather than relaunching a
// program in the tab, and *New task…* and *Keybinds* are this window's
// counterparts of Shepherdr's *New space* and *Keybinds* (see `lib/menu.js`).

import { View, div } from "gpui-kit";
import { v_flex } from "gpui-base";
import { closeOverlay, openOverlay, panes, props, run, setShared, spaces, terminals, theme } from "herdr";

import { attach, downNotice, reason } from "./lib/client.js";
import {
  appMenu,
  firstPickable,
  isCoordinator,
  paneMenu,
  renamable,
  restartable,
  stepPick,
  switchAgentMenu,
  tabMenu,
  tasksMenu,
} from "./lib/menu.js";
import { menuRow, openAddTask, openNewSpace, openSettings } from "./lib/panel.js";
import { parseTabName } from "./lib/tabstrip.js";
import { roleWrites, sendWrites, switchFailure } from "./lib/settings.js";
import { RADIUS, TEXT } from "./lib/tokens.js";

/**
 * The rows' glyphs, as paths in this mod's own folder: Shepherdr's own SVGs (see
 * the header of `icons/*.svg`), which every shprd install carries.
 */
const ICON = {
  "square-pen": "mods/shprd-menu/icons/square-pen.svg",
  "rotate-ccw": "mods/shprd-menu/icons/rotate-ccw.svg",
  x: "mods/shprd-menu/icons/x.svg",
  plus: "mods/shprd-menu/icons/plus.svg",
  keyboard: "mods/shprd-menu/icons/keyboard.svg",
  terminal: "mods/shprd-menu/icons/terminal.svg",
  "split-right": "mods/shprd-menu/icons/split-right.svg",
  "split-down": "mods/shprd-menu/icons/split-down.svg",
  zoom: "mods/shprd-menu/icons/zoom.svg",
};

export default class Menu extends View {
  init(_props, cx) {
    this.cx = cx;
    this.at = 0;
    this.handle = cx.focus_handle();
    this.handle.focus();
    this.client = null;
    this.failure = null;
    // A plain line under the rows: what a switch did.
    this.notice = null;
    // `null` is the menu itself; "switch" is the *Switch agent* list.
    this.view = null;
    // The roster, read when the list is first asked for.
    this.roster = null;
    this.at = firstPickable(this.rows());
  }

  /** What this copy is a menu for, from its props. */
  kind() {
    const wired = props();
    if (wired?.tab === "tab" || wired?.tab === "pane" || wired?.tab === "tasks") return wired.tab;
    return "global";
  }

  /** The tab this menu is about, or null when it is gone. */
  tab() {
    const target = props()?.target ?? {};
    for (const space of spaces() ?? []) {
      const found = (space.tabs ?? []).find((tab) => tab.id === target.id);
      if (found) return { tab: found, space };
    }
    return null;
  }

  /** The rows this menu draws, in the order `lib/menu.js` gives them. */
  rows() {
    const wired = props();
    if (this.view === "switch") {
      return switchAgentMenu({
        roster: this.roster,
        current: this.current ?? null,
        loading: this.roster === null && !this.failure,
      });
    }
    switch (this.kind()) {
      case "tasks":
        return tasksMenu(wired?.tasks ?? {});
      case "tab": {
        const found = this.tab();
        if (!found) return appMenu();
        return tabMenu({
          id: found.tab.id,
          restartable: restartable(found.tab, panes()),
          coordinator: isCoordinator(found.tab),
          renamable: renamable(found.tab),
        });
      }
      case "pane": {
        const target = wired?.target ?? {};
        const all = terminals() ?? [];
        const term = all.find((entry) => entry?.address === target.terminal);
        const parent = term?.parent
          ? all.find((entry) => entry?.address === term.parent)
          : null;
        return paneMenu({
          pane: target.pane ?? null,
          sendBack: parent
            ? { name: parent.name || parent.address, terminal: parent.address }
            : null,
        });
      }
      default:
        return appMenu();
    }
  }

  /**
   * Runs one row and closes the menu.
   *
   * The commands are the app's own; the three that are not are this mod's:
   * *Rename…* opens the prompt dialog, *Restart* is the service's `task.retry`,
   * *New task…* shows the Tasks panel's own form and *Keybinds* is this window's own
   * list (`shprd-keybinds`, Shepherdr's wording).
   */
  choose(index) {
    // The row the person saw, not the one that now sits at that index: the list
    // is recomputed from live state, and a tab that went away shifts it.
    const row = (this.drawn ?? this.rows())[index];
    if (!row || row.sep || row.heading || row.note || row.disabled) return;
    // The two rows that move within the popup: they close nothing.
    if (row.id === "switch-agent") {
      this.view = "switch";
      this.at = firstPickable(this.rows());
      this.loadRoster();
      this.cx?.notify?.();
      return;
    }
    if (row.id === "back") {
      this.view = null;
      this.notice = null;
      this.at = firstPickable(this.rows());
      this.cx?.notify?.();
      return;
    }
    if (row.action === "switch") {
      this.switchTo(row.program);
      return;
    }
    if (row.id !== "restart") closeOverlay(props()?.overlay);
    // The Tasks panel's popups hand the pick back through a shared request the
    // panel takes (its commands do not exist while it is not the shown child).
    if (row.pick) {
      setShared("tasks.choice", { ...row.pick, at: Date.now() });
      return;
    }
    if (row.id === "edit-instructions") {
      openSettings({ page: "prompts" });
      return;
    }
    if (row.command) {
      run(row.command.name, row.command.args ?? {});
      return;
    }
    if (row.id === "rename") {
      const found = this.tab();
      if (!found) return;
      openOverlay({
        mod: "shprd-prompt",
        kind: "dialog",
        modal: true,
        width: 400,
        height: 196,
        props: {
          title: "Rename tab",
          value: found.tab.named ? found.tab.name : "",
          placeholder: found.tab.name,
          command: { name: "tab.rename", args: { id: found.tab.id } },
          verb: "Save",
        },
      });
      return;
    }
    if (row.id === "restart") {
      const found = this.tab();
      const task = parseTabName(found?.tab?.name).task;
      // The popup stays up while the retry is sent: a refusal is drawn under
      // the rows, where it can be read, and the popup closes on success.
      if (task) this.restart(task);
      else closeOverlay(props()?.overlay);
      return;
    }
    if (row.id === "new-space") {
      openNewSpace();
      return;
    }
    if (row.id === "new-task") {
      openAddTask();
      return;
    }
    if (row.id === "keybinds") {
      run("mod.open", { name: "shprd-keybinds" });
    }
  }

  /** Reads the roster and the coordinator's current program once. */
  async loadRoster() {
    if (this.roster !== null) return;
    try {
      const next = await attach(this.client, { wait: (ms) => this.cx?.sleep?.(ms) });
      if (!next.client) {
        this.failure = downNotice();
        this.cx?.notify?.();
        return;
      }
      this.client = next.client;
      this.roster = await this.client.roster();
      const settings = await this.client.settings().catch(() => null);
      const entry = (settings?.values ?? []).find(
        (item) => item?.key === "roles.coordinator.agent",
      );
      this.current = entry?.value ?? null;
    } catch (err) {
      this.failure = reason(err);
    }
    this.cx?.notify?.();
  }

  /**
   * Writes the coordinator's program for this repository.
   *
   * The running coordinator is not restarted: shprd starts it from the role when
   * `shprd serve` starts, so the menu says when the change takes hold instead of
   * implying it already has.
   */
  async switchTo(program) {
    // A second press while the first is on its way would send the writes twice
    // and its refusal would overwrite the first one's words (ND13).
    if (this.busy) return;
    this.busy = true;
    try {
      const next = await attach(this.client, { wait: (ms) => this.cx?.sleep?.(ms) });
      if (!next.client) {
        this.failure = downNotice();
        this.cx?.notify?.();
        return;
      }
      this.client = next.client;
      // One builder for every role write: a new program is never left with the
      // old one's model, effort or access mode (`selectionWrites`).
      const settings = await this.client.settings().catch(() => null);
      // Without the settings the layer that answers is unknown and `before` would
      // be all null: write nothing rather than the program alone (ND11).
      if (!settings) {
        this.failure = "Could not read the settings, so the agent was not changed. Try again.";
        this.cx?.notify?.();
        return;
      }
      const value = (key) => (settings?.values ?? []).find((item) => item?.key === key)?.value ?? null;
      const before = {
        agent: value("roles.coordinator.agent"),
        model: value("roles.coordinator.model"),
        effort: value("roles.coordinator.effort"),
        fast: value("roles.coordinator.fast") === true,
        perm: value("roles.coordinator.perm"),
      };
      const after = { agent: program, model: null, effort: null, fast: false, perm: null };
      // The layer that answers the program now: this menu has no "Applies to"
      // control, so it writes where the value lives (a repo's own entry, else
      // the person's) instead of demanding a switch it cannot offer (ND11).
      const agentRow = (settings.values ?? []).find((item) => item?.key === "roles.coordinator.agent");
      const forRepo = agentRow?.source === "repo_entry";
      const plan = roleWrites(settings, "coordinator", before, after, forRepo);
      if (plan.blocked) {
        this.failure = plan.blocked;
        this.cx?.notify?.();
        return;
      }
      // A refused write puts back what the switch had already written; no answer
      // undoes nothing against a service that is not there.
      const sent = await sendWrites(
        (key, value, forRepo) => this.client.putSetting(key, value, forRepo),
        settings,
        plan.writes,
        forRepo,
      );
      if (sent.error) {
        this.failure = switchFailure(sent, reason(sent.error));
        this.cx?.notify?.();
        return;
      }
      this.current = program;
      this.failure = null;
      this.notice = "Saved. The coordinator runs it the next time it starts.";
    } catch (err) {
      this.failure = reason(err);
    } finally {
      this.busy = false;
    }
    this.cx?.notify?.();
  }

  /**
   * Restarts the task's agent: the service's retry, not a program started here.
   *
   * A refusal (a task that already landed, a second attempt while one is open) is
   * the service's words and is drawn under the rows rather than swallowed: a
   * click that did nothing has to say why.
   */
  async restart(task) {
    if (this.busy) return;
    this.busy = true;
    try {
      const next = await attach(this.client, { wait: (ms) => this.cx?.sleep?.(ms) });
      if (!next.client) {
        this.failure = downNotice();
        this.cx?.notify?.();
        return;
      }
      this.client = next.client;
      // The action route's envelope is `{kind, task}`: the kind names the verb
      // (`task.retry`), exactly as `shprd-tasks` and the Accept card send it.
      await this.client.action({ kind: "task.retry", task });
      this.failure = null;
      closeOverlay(props()?.overlay);
      return;
    } catch (err) {
      this.failure = reason(err);
    } finally {
      this.busy = false;
    }
    this.cx?.notify?.();
  }

  render() {
    const t = theme();
    const list = this.rows();
    this.drawn = list;
    return v_flex()
      .id("menu")
      .track_focus(this.handle)
      .size_full()
      .min_h(0)
      .p(5)
      .bg(t.popover)
      .text_size(TEXT.body)
      .on_key_down((event, cx) => {
        // ↑ and ↓ step over headings, notes, separators and dimmed rows.
        if (event.key === "down") this.at = stepPick(list, this.at, 1);
        else if (event.key === "up") this.at = stepPick(list, this.at, -1);
        else if (event.key === "enter") this.choose(this.at);
        else if (event.key === "escape") closeOverlay(props()?.overlay);
        else return;
        cx?.notify?.();
      })
      .children(list.map((row, index) => this.row(t, row, index)))
      .when(Boolean(this.notice) && !this.failure, (el) =>
        el.child(
          div().px(8).pt(4).text_size(TEXT.label).text_color(t.dim).child(this.notice),
        ),
      )
      .when(Boolean(this.failure), (el) =>
        el.child(
          div()
            .px(8)
            .pt(4)
            .text_size(TEXT.label)
            .text_color(t.blocked)
            .child(this.failure),
        ),
      );
  }

  /** One line of a menu: a separator, a heading, a note, or a row. */
  row(t, item, index) {
    if (item?.sep) return div().mx(8).my(4).h(1).bg(t.border);
    if (item?.heading) {
      return div()
        .h(28)
        .flex_none()
        .px(8)
        .flex()
        .items_center()
        .text_size(TEXT.label)
        .font_medium()
        .text_color(t.dim)
        .child(item.heading);
    }
    if (item?.note) {
      return div()
        .flex_none()
        .px(8)
        .py(6)
        .text_size(TEXT.label)
        .text_color(t.dim)
        .child(item.note);
    }
    return div()
      .flex_none()
      .when(index === this.at, (el) => el.bg(t.selected).rounded(RADIUS.control))
      .child(
        menuRow(t, `mi-${index}`, item.label, {
          icon: item.icon ? (ICON[item.icon] ?? null) : null,
          hint: item.hint ?? null,
          disabled: Boolean(item.disabled),
          onClick: () => this.choose(index),
        }),
      );
  }
}
