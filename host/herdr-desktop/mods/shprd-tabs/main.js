// The tab bar: the shown space's tabs as Shepherdr draws them — 24 px pills with
// the program's icon, the tab's name, a spinner while it works, a count badge and
// the close mark on the shown one — then the "+" menu, the side panel's buttons
// and the window's own.
//
// In shprd the tabs of one space are one task's terminals: its worker and its
// reviewer (`shprd_mux`'s one-space-per-task rule). The tab's title is what says
// which (`<agent>·<task>`, `<agent>·<task>·review`), and Herdr's live status is
// what says how it is doing; `lib/tabstrip.js` joins those with the service's own
// word for the task, so a pill is never a guess. A backup that takes a task over
// keeps the worker's own tab and title and only changes the agent on it, so its
// pill reads as the worker it now is.
//
// Ported from Shepherdr's tab bar (MIT):
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `mods/tabs-tasks/main.js` (the pill row: the program's icon, the name
//   cut at 170 px, a spinner while working, the count badge, the dot, the close
//   mark on the shown pill; double-click renames, right-click opens the tab menu,
//   drag moves, wheel steps tabs; then the "+", Files / Changes / Tasks with their
//   icons and counts, and the window's buttons), `lib/ui.js` (`H`, `countBadge`)
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik
//
// The side panel's buttons open the layout's stacks — `layout.select` then
// `layout.show` — because the panel is a stack in `layouts/shprd.json`, not
// something a mod draws. Settings is not one of them: it opens over the window
// as Shepherdr's own settings do (`openSettings()` in `lib/panel.js`), from the
// sidebar's footer row, so the panel keeps its stacks for the work. The "+" menu
// and the two context menus are mods of their own (`shprd-new-menu`, `shprd-menu`),
// opened over this bar as popups; what *Starting an agent* runs is the service's
// (`POST /api/agents`), never a program this mod starts.

import { View, div, image, svg } from "gpui-kit";
import { h_flex } from "gpui-base";
import {
  agents,
  knownAgents,
  layout,
  nextCommand,
  openOverlay,
  panes,
  run,
  setShared,
  settings,
  shared,
  spaces,
  theme,
  window,
} from "herdr";

import { adoptCache, attach, downNotice, forgetAll, heldLine, isMiss, onNoService, onReadError, readBoard, reason, singleFlight, syncRepo, watchSwitch } from "./lib/client.js";
import { agentsMoved } from "./lib/agentwatch.js";
import { followFeed } from "./lib/feed.js";
import {
  MENU,
  appMenu,
  isCoordinator,
  menuHeight,
  tabMenuHeight,
  newMenu,
  renamable,
  restartable,
  tabMenu,
} from "./lib/menu.js";
import { clearStaleRequests, closeTab, countsBadge, harnessIcons, openAddTask, openNewSpace, paletteCommand, sweepTaskTabs } from "./lib/panel.js";
import { WELCOME_KEY, welcomeWanted } from "./lib/welcome.js";
import { panelButtons, pillRelease, rememberPanel, seenWith, shownPanel, strayTab, tabRows, coordinatorProgram } from "./lib/tabstrip.js";
import { RADIUS, TEXT, surfaceInk, tone } from "./lib/tokens.js";

/** How often the bar keeps a shprd space on its coordinator's tab, ms (Herdr's own data, no request). */
const KEEP_MS = 1000;
/**
 * The floor under the bar's look at the shown tab and panel, ms. Herdr's agent state and the
 * shown tab repaint the bar and ask for a look at once; the timer stays only for the layout's
 * shown panel, which Herdr gives no change signal for.
 */
const LOOK_MS = 2000;

/**
 * How wide the bar has to be for a panel button to keep its word.
 *
 * Shepherdr's 1100 (`mods/tabs-tasks/main.js:187`): below it the buttons are their
 * icons and their counts, and the open one keeps its label.
 */
const ROOMY = 1100;

/** The program icon's size in a pill, and the spinner's (Shepherdr's 14 and 12). */
const ICON = 14;
const SPINNER = 12;

/**
 * The side panel's icons, in this mod's own folder.
 *
 * They are Shepherdr's own SVGs (see the header of `icons/*.svg`): the app's
 * shipped `mods/files/file.svg` and `mods/changes/changes.svg` would be Herdr's
 * Apache-2.0 assets, which this repository may not carry, and a path into
 * another mod's folder is a file `herdr-app check` cannot see. Changes takes
 * `git-compare`, which is the glyph Shepherdr's own icon set has for it.
 */
const PANEL_ICON = {
  files: "mods/shprd-tabs/icons/files.svg",
  changes: "mods/shprd-tabs/icons/git-compare.svg",
  tasks: "mods/shprd-tabs/icons/tasks.svg",
  settings: "mods/shprd-tabs/icons/settings.svg",
};

/** The pill's spinner and its close mark, from the same set. */
const SPINNER_ICON = "mods/shprd-tabs/icons/spinner.svg";
const CLOSE_ICON = "mods/shprd-tabs/icons/x.svg";

export default class Tabs extends View {
  init(_props, cx) {
    this.cx = cx;
    this.state = null;
    this.client = null;
    /** Why the board is held or stale ([`heldLine`]); null when it is fresh. */
    this.failure = null;
    this.holding = null;
    /** Harness icons by id (`{icon, tint}`), from the app's known agents: a task tab wears its agent's. */
    this.icons = {};
    this.iconsRead = false;
    /** The shown tab at the last sweep of ended tasks' tabs: leaving a tab is what closes it. */
    this.sweptActive = null;
    // What the panel showed in each space, and the space seen last: the panel
    // comes back as it was when a space is shown again (`rememberPanel`).
    this.memory = new Map();
    this.lastSpace = null;
    // The roster, read once from the service: the "+" menu's rows are its
    // programs, and the bar asks for the popup's height before it opens, so the
    // two must agree about how many rows there are. `undefined` is "not read
    // yet"; `null` is "the service could not say", which the menu shows.
    this.roster = undefined;
    // The settings document and the harnesses' icons: the coordinator's tab wears
    // its role's name and the icon of the harness the role runs now.
    this.settings = null;
    this.icons = {};
    this.iconsRead = false;
    // The bar's width, from its own size change: a button keeps its word only
    // when there is room for it (Shepherdr's rule).
    this.width = 0;
    // The pill a left press went down on: a drag to another pill is a `tab.move`,
    // a release on the same one is a `tab.select`.
    this.pressed = null;
    // One board per repository, as every board pane keeps (ND19): a switch of space
    // draws the shown repository's board at once, and the bar reads it from the
    // reader's entry for that repository, not for the one just left.
    adoptCache(this);
    this.refresh();
    // The board comes from the window's one reader (`lib/feed.js`, D17), and the settings
    // are read again only when the change file moved (a settings write touches it), not
    // on every beat (D17 (3)).
    followFeed(this, cx, {
      onStamp: (cx) => {
        this.settingsDue = true;
        this.refresh(cx);
      },
    });
    // Keeping the coordinator's tab selected may select a tab and write shared state:
    // that is a beat's work, never `render`'s (D19).
    watchSwitch(this, cx);
    cx.timer.every(KEEP_MS, () => this.keepCoordinator(this.space()));
    cx.timer.every(LOOK_MS, () => this.look());
    // The keys' way in (`layout:shprd` in keys.json): Ctrl+Shift+N comes here as
    // `new-task`, because this bar is always on screen and the Tasks panel's own
    // mod is not when the panel is hidden — so it is shown first, then asked for
    // its form (Shepherdr's `tabs-tasks.newspace`). One `nextCommand` at a time.
    cx.spawn(async () => {
      for (;;) {
        const command = await nextCommand();
        if (command === "new-task") openAddTask();
        if (command === "new-space") openNewSpace();
        if (command === "open-coordinator") this.openCoordinator();
        // Ctrl+Shift+W: the shown tab closes, and a space's only tab (the coordinator's) leaves a keeper (SHP-28).
        if (command === "close-tab") closeTab();
        // The command palette's shprd entries (`PALETTE` in `lib/jump.js`, `mod.json`).
        if (paletteCommand(command)) continue;
        // Ctrl+Shift+A: the Tasks panel, shown (never toggled away).
        if (command === "show-tasks") {
          this.showPanel("tasks");
          // On Tasks, not on whichever view the panel last had: the panel's mod
          // takes this request (it may not be loaded until the stack is shown).
          setShared("tasks.choice", { menu: "view", key: "tasks", at: Date.now() });
        }
        // F2 and Shift+F2 (`layout:shprd`): Herdr's own rename keys would rename
        // with its stock box, so inside this layout they come here and open
        // shprd's prompt instead, which keeps shprd's naming.
        if (command === "rename-tab") this.renameActiveTab();
        if (command === "rename-space") this.renameActiveSpace();
      }
    });
  }

  /**
   * Reads the board once; the pills fall back to Herdr's own status alone.
   *
   * A restarted service is noticed by `attach` (the id in `service.json` moved),
   * so the bar takes the new client and re-reads the board instead of keeping the
   * old words beside it (M10 gate bug 5).
   */
  refresh(cx = this.cx) {
    // One read at a time: a refresh asked for while another runs is folded into
    // one more run after it, never started beside it.
    return singleFlight(this, () => this.readOnce(cx));
  }

  /** One read of the service and one repaint; [`refresh`] is what callers use. */
  async readOnce(cx) {
    try {
      const next = await attach(this.client, { wait: (ms) => cx.sleep(ms) });
      if (!next.client) {
        // A service being replaced keeps the pills for a minute under a quiet line (ND21).
        if (!onNoService(this)) {
          forgetAll(this);
          this.failure = downNotice();
        }
        cx.notify();
        return;
      }
      const restarted = next.client !== this.client && this.client !== null;
      this.client = next.client;
      const changed = await readBoard(this);
      this.failure = null;
      this.holding = null;
      // Once, then when the change file moved: a role's new program shows without a
      // restart, and an idle bar asks nothing.
      let settingsMoved = false;
      if (this.settings === null || this.settingsDue || restarted) {
        this.settingsDue = false;
        const before = this.settings;
        this.settings = await this.client.settings().catch(() => {
          this.settingsDue = true;
          return this.settings;
        });
        settingsMoved = this.settings !== before;
      }
      await this.readIcons();
      // A 304 is the board the bar already draws: nothing to sweep and no repaint (D19).
      if (!changed && !settingsMoved && this.roster !== undefined) return;
      // The first sweep after a start also closes a restored tab of a task that
      // landed meanwhile, shown or not; leftover focus requests are cleared.
      sweepTaskTabs(this.state, { startup: !this.startupSwept });
      if (Array.isArray(this.state?.tasks)) this.startupSwept = true;
      clearStaleRequests(this.state);
      // The pills are painted before the roster is asked for: the roster can take
      // a moment (a program that lists its own models is a process), and a bar
      // that waits for it is a bar with no counts on the first frame. The "+"
      // menu gets it when it is there, and reads it itself when it is not.
      cx.notify();
      if (this.roster === undefined) {
        this.roster = await this.client.roster().catch(() => null);
      }
    } catch (err) {
      // A restarted service answers with another id, so the next look finds the
      // new port rather than dialling a dead one; the pills keep working without
      // it, on the host's status alone.
      if (!isMiss(err)) this.client = null;
      onReadError(this, err);
    }
    cx.notify();
  }

  /** The harnesses' icons, from Herdr's list of agents (once; a failure leaves none). */
  async readIcons() {
    if (this.iconsRead) return;
    this.iconsRead = true;
    try {
      this.icons = harnessIcons(await knownAgents());
    } catch {
      // No icons yet: the tab is words only, and the next paint asks again.
      this.iconsRead = false;
    }
  }

  /**
   * Shows one of the side panel's stacks, or hides the panel when that stack is
   * the one already showing. What is showing is read from the layout, never kept
   * here, so a button never disagrees with the panel.
   */
  panel(child) {
    if (shownPanel(layout()) === child) {
      run("layout.hide", { id: "panel" });
      this.memory.set(this.space()?.id, null);
    } else {
      this.showPanel(child);
    }
    this.cx?.notify?.();
  }

  /** Shows one stack of the side panel, whatever the panel was doing. */
  showPanel(child) {
    run("layout.select", { stack: "panel-body", child });
    run("layout.show", { id: "panel" });
    const space = this.space()?.id;
    if (space) this.memory.set(space, child);
    this.cx?.notify?.();
  }

  /**
   * What the bar used to do while drawing: closing an ended task's tab when the shown
   * tab changed, and putting a space's panel back. Both close tabs, write shared
   * state or run layout commands, which is a beat's work and never `render`'s (D19).
   */
  look() {
    try {
      const rows = tabRows(this.space(), panes(), this.state, coordinatorProgram(this.settings, this.icons), this.icons);
      // Leaving a tab is when an ended task's tab can close: sweep when the shown tab changes.
      const shownTab = rows.find((row) => row.active)?.id ?? null;
      if (shownTab !== this.sweptActive) {
        this.sweptActive = shownTab;
        sweepTaskTabs(this.state);
      }
      this.syncPanel();
    } catch {
      // A window that is changing has nothing to look at; the next beat will.
    }
  }

  /**
   * Puts back the panel a space had when it is shown again.
   *
   * It runs on a look of the bar and does something only on the look where the
   * shown space changed to one that was seen before; the rest of the time it
   * records what the layout shows.
   */
  syncPanel() {
    const seen = rememberPanel(
      this.memory,
      this.lastSpace,
      this.space()?.id ?? null,
      shownPanel(layout()),
    );
    this.lastSpace = seen.last;
    if (seen.restore === undefined) return;
    if (seen.restore === null) {
      run("layout.hide", { id: "panel" });
    } else {
      run("layout.select", { stack: "panel-body", child: seen.restore });
      run("layout.show", { id: "panel" });
    }
  }

  /**
   * Keeps a shprd space showing its coordinator: if Shepherdr's Assistant tab
   * became the active one, the coordinator's tab is selected again (at most once
   * a second), and shprd's spaces are noted in Shepherdr's `coordinator.seen` so
   * its tab bar never adds an Assistant to them.
   */
  keepCoordinator(space) {
    try {
      const servedRows = this.state?.spaces ?? [];
      const served = servedRows.some((row) =>
        row?.herdr_id ? row.herdr_id === space?.id : Boolean(space?.folder) && row?.folder === space?.folder,
      );
      const stray = strayTab(space, panes(), { served });
      if (stray && Date.now() - (this.strayAt ?? 0) > 1000) {
        this.strayAt = Date.now();
        run("tab.select", { id: stray });
      }
      const seen = seenWith(shared("coordinator.seen"), spaces(), servedRows);
      if (seen) setShared("coordinator.seen", seen);
      // The centre's empty screen: published only when the verdict changes.
      const want = welcomeWanted(space, panes(), servedRows);
      const now = shared(WELCOME_KEY)?.space ?? null;
      if (want !== now) setShared(WELCOME_KEY, want ? { space: want } : null);
    } catch {
      // A window that cannot answer now is asked again on the next draw.
    }
  }

  /** Opens the coordinator's chat: its closed tab comes back, or one starts (the service's). */
  async openCoordinator() {
    try {
      const next = await attach(this.client, { wait: (ms) => this.cx.sleep(ms) });
      await next.client?.openCoordinator();
    } catch {
      // The empty screen and the chat say it when the service cannot.
    }
  }

  /** The space the bar is drawing, or null. */
  space() {
    return spaces().find((entry) => entry.active) ?? null;
  }

  /**
   * The tab menu: Rename…, Restart when the tab can, Close tab.
   *
   * It opens at the pointer, 236 wide as Shepherdr's does
   * (`mods/tabs-tasks/main.js:166`), and its height comes from the rows it will
   * draw, so a menu is never taller or shorter than what is in it.
   */
  tabMenu(row) {
    const tab = this.space()?.tabs?.find((entry) => entry.id === row.id) ?? { id: row.id, name: row.name };
    const rows = tabMenu({
      id: row.id,
      restartable: restartable(row, panes()),
      coordinator: isCoordinator(tab),
      renamable: renamable(tab),
    });
    openOverlay({
      mod: "shprd-menu",
      kind: "popup",
      width: MENU.tab,
      height: tabMenuHeight(rows, {
        restartable: restartable(row, panes()),
        coordinator: isCoordinator(tab),
        installed: (this.roster?.programs ?? []).filter((program) => program?.installed).length,
      }),
      props: { tab: "tab", target: { id: row.id, space: this.space()?.id ?? null } },
    });
  }

  /** The app menu: a right-click on the bar's own empty part. */
  appMenu() {
    const rows = appMenu();
    openOverlay({
      mod: "shprd-menu",
      kind: "popup",
      width: MENU.app,
      height: menuHeight(rows),
      props: { tab: "global" },
    });
  }

  /**
   * The "+" menu: Terminal, New task…, and the roster's programs (1–9).
   *
   * The popup is as tall as its rows — the roster was read when the bar started,
   * so the height is known here and the menu is never a box with dead space at
   * the bottom. What the rows run is the menu mod's business; the roster is passed
   * with them so the two cannot disagree.
   */
  newMenu() {
    const rows = newMenu({ roster: this.roster ?? null, loading: this.roster === undefined });
    openOverlay({
      mod: "shprd-new-menu",
      kind: "popup",
      width: MENU.new,
      height: menuHeight(rows, { status: true }),
      props: { roster: this.roster ?? null },
    });
  }

  /**
   * The rename prompt, as Shepherdr's *Rename tab*: 400 × 196, the field holding
   * the name given (empty when nobody named it, so the tab keeps its number).
   *
   * `tab.rename` is Herdr's own verb and the app's own title ownership: shprd
   * names a tab `<agent>·<task>` when it opens it, and a rename is the person
   * taking the name back. The pill then stops reading the name as a title
   * (`lib/tabstrip.js` `parseTabName`), which is exactly what a renamed tab is.
   */
  rename(row) {
    openOverlay({
      mod: "shprd-prompt",
      kind: "dialog",
      modal: true,
      width: 400,
      height: 196,
      props: {
        title: "Rename tab",
        // The field holds the name someone gave it; a tab nobody named keeps its
        // number, which is the placeholder (Shepherdr's `renameTab`).
        value: row.named ? row.name : "",
        placeholder: row.name,
        command: { name: "tab.rename", args: { id: row.id } },
        verb: "Save",
      },
    });
  }

  /** F2: the rename prompt for the shown tab, as a double-click on its pill. */
  renameActiveTab() {
    const row = tabRows(this.space(), panes(), this.state, coordinatorProgram(this.settings, this.icons), this.icons).find((entry) => entry.active);
    // A tab shprd titled keeps its title: it is how shprd finds the tab again.
    if (row && renamable({ name: row.name })) this.rename(row);
  }

  /**
   * Shift+F2: the rename prompt for the active space.
   *
   * A space still carrying shprd's old default name (`shprd · <repo>`) is not renamed
   * here: shprd would rename it back to the repository's name on its next start. Any
   * other space is renamed as it is: shprd finds its own by a mark, not by its name.
   */
  renameActiveSpace() {
    const space = this.space();
    if (!space) return;
    // An old-default name is not worth renaming: shprd restores the bare name.
    if (String(space.name ?? "").startsWith("shprd · ")) return;
    openOverlay({
      mod: "shprd-prompt",
      kind: "dialog",
      modal: true,
      width: 400,
      height: 196,
      props: {
        title: "Rename space",
        value: String(space.name ?? ""),
        placeholder: String(space.name ?? ""),
        command: { name: "space.rename", args: { id: space.id } },
        verb: "Save",
      },
    });
  }

  render() {
    syncRepo(this);
    const t = theme();
    const colors = tone(t);
    const space = this.space();
    const rows = tabRows(space, panes(), this.state, coordinatorProgram(this.settings, this.icons), this.icons);
    // Herdr's agent state or the shown tab moved: look now, from a task, never from `render` (D19).
    const moved = agentsMoved(this, agents());
    if (moved || (rows.find((row) => row.active)?.id ?? null) !== this.sweptActive) this.cx?.spawn?.(async () => this.look());
    // The shown tab joins the sheet: it takes the program's color under it when the
    // tab holds one program (or a zoomed one), else the sheet's background.
    const shown = rows.find((row) => row.active);
    const onSheet = shown ? panes().filter((p) => p.tab === shown.id) : [];
    const surface = (onSheet.find((p) => p.zoomed) ?? (onSheet.length === 1 ? onSheet[0] : null))?.program_background ?? null;
    const pills = rows.map((row) => this.pill(t, colors, row, surface));
    // The buttons are data until they are drawn: the same list is what says which
    // stacks the panel has, and each becomes one element below.
    const buttons = panelButtons(this.state, shownPanel(layout()));
    const w = window();
    // A bare window with its own title bar keeps the traffic lights clear: the
    // bar's left padding grows by whatever the sidebar does not cover.
    const lightsPadding = this.lightsPadding(w);
    return h_flex()
      .id("tabs-bar")
      .size_full()
      .min_w(0)
      .px(10)
      .pl(lightsPadding)
      .gap(3)
      .items_center()
      .bg(t.chrome)
      .text_size(TEXT.label)
      .on_size_change((size, cx) => {
        this.width = size?.width ?? 0;
        cx?.notify?.();
      })
      .on_mouse_up("left", () => {
        this.pressed = null;
      })
      // A wheel over the bar steps the tabs: wheeling down (a negative delta.y in
      // gpui, where a positive one scrolls the content down) goes to the next one,
      // as every tab strip does; less than one line of movement is a stray event.
      .on_scroll_wheel((event) => {
        if (Math.abs(event?.delta?.y ?? 0) >= 1) {
          run(event.delta.y > 0 ? "tab.prev" : "tab.next");
        }
      })
      // The bar's own right-click: the app's menu (New task…, Keybinds). A pill's
      // own press stops here first, so a tab's menu is the tab's.
      .on_mouse_down("right", (_event, cx) => {
        cx?.stop_propagation?.();
        this.appMenu();
      })
      .when(heldLine(this) !== null, (el) =>
        el.child(div().flex_none().text_size(TEXT.id).text_color(t.dim).child(heldLine(this))),
      )
      .child(
        h_flex()
          .id("tab-scroll")
          .flex_1()
          .min_w(0)
          .h_full()
          .gap(3)
          .items_center()
          .overflow_x_scrollbar()
          .children(pills),
      )
      .child(this.addButton(t))
      .child(
        h_flex()
          .gap(3)
          .items_center()
          .flex_none()
          .children(buttons.map((button) => this.button(t, colors, button))),
      )
      .when(Boolean(w?.buttons), (el) =>
        el
          .child(this.windowButton(t, "minimize", "−", () => run("window.minimize")))
          .child(
            this.windowButton(t, "maximize", w?.maximized ? "❐" : "□", () =>
              run("window.maximize"),
            ),
          )
          .child(this.windowButton(t, "close-window", "✕", () => run("window.close"))),
      );
  }

  /**
   * The bar's left padding: 10, unless this is a macOS window drawing its own
   * title bar with the sidebar hidden, and then enough to clear the lights.
   *
   * Shepherdr's `lightsPadding` (`mods/tabs-tasks/main.js:174-178`), with the
   * layout's own `traffic_lights` and the app's zoom, because a bar under the
   * window's traffic lights is a bar whose first pill cannot be clicked.
   */
  lightsPadding(w) {
    const root = layout();
    const sidebar = find(root, "sidebar");
    if (
      w?.platform !== "macos" ||
      w?.titlebar !== "none" ||
      w?.fullscreen ||
      !Array.isArray(root?.traffic_lights)
    ) {
      return 10;
    }
    const zoom = Number(settings()?.zoom) || 1;
    const covered = sidebar?.hidden ? 0 : (sidebar?.size?.px ?? 0);
    return Math.max(10, (root.traffic_lights[0] + 64) / zoom - covered);
  }

  /**
   * The 24 px "+" after the pills: Shepherdr's `tab-new` button, which opens the
   * `+` menu (`mods/tabs-tasks/main.js:208`).
   */
  addButton(t) {
    return div()
      .id("tab-new")
      .w(24)
      .h(24)
      .flex_none()
      .flex()
      .items_center()
      .justify_center()
      .rounded(RADIUS.control)
      .cursor_pointer()
      .text_size(TEXT.body)
      .text_color(t.dim)
      .hover((style) => style.bg(t.hover).text_color(t.foreground))
      // The bar is the window's drag handle (`window_drag` in the layout), so a
      // press on a control must not start a drag: it stops here.
      .on_mouse_down("left", (_event, cx) => cx?.stop_propagation?.())
      .on_click(() => this.newMenu())
      .child("+");
  }

  /** One window button (only where the system draws none: Windows and Linux). */
  windowButton(t, id, glyph, onClick) {
    return div()
      .id(id)
      .w(24)
      .h(24)
      .flex_none()
      .flex()
      .items_center()
      .justify_center()
      .rounded(RADIUS.control)
      .cursor_pointer()
      .text_color(t.dim)
      .hover((style) => style.bg(t.hover).text_color(t.foreground))
      // The bar is the window's drag handle (`window_drag` in the layout), so a
      // press on a control must not start a drag: it stops here.
      .on_mouse_down("left", (_event, cx) => cx?.stop_propagation?.())
      .on_click(onClick)
      .child(glyph);
  }

  /**
   * One pill: the program's icon, the name cut at 170 px, a spinner while it
   * works, the count badge, and the close mark on the shown tab.
   *
   * 24 px tall, as Shepherdr's is (`H.sm`, `mods/tabs-tasks/main.js:157`). The
   * agent and the task are the title shprd gave the tab, so a person reading the
   * bar sees exactly what the run opened; the role and the status word are not
   * drawn, because Shepherdr's pill has neither and the badge and the spinner say
   * what matters.
   */
  pill(base, colors, row, surface = null) {
    // The shown tab is the sheet's top edge: its program's surface, its ink.
    const t = row.active && surface ? surfaceInk(base, surface) : base;
    const fill = row.tone === "dim" ? t.dim : (colors[row.color ?? row.tone] ?? t.dim);
    const sheet = row.active ? surface ?? t.background : t.hover;
    const line = sheet;
    return h_flex()
      .id(`tab-${row.id}`)
      // Every tab is the same shape on the same baseline: 36 px, rounded top corners,
      // square bottom on the strip. The inactive ones are only dimmer.
      .h(36)
      .self_end()
      .px(14)
      .rounded_t(10)
      .flex_none()
      .gap(6)
      .items_center()
      .bg(sheet)
      .text_size(TEXT.body)
      .text_color(row.active ? t.foreground : t.muted)
      .cursor_pointer()
      .when(!row.active, (el) =>
        el.hover((style) => style.bg(t.selected).text_color(t.foreground)),
      )
      .on_mouse_down("left", (event, cx) => {
        cx?.stop_propagation?.();
        this.pressed = row;
        // A double-click renames, as Shepherdr's pill does.
        if ((event?.click_count ?? 0) === 2 && renamable({ name: row.name })) this.rename(row);
      })
      .on_mouse_up("left", () => {
        const from = this.pressed;
        this.pressed = null;
        // A click selects; a drag across the bar moves the pressed tab to where it
        // was dropped. The host counts a tab's index from one (Shepherdr's
        // `tab.move`, `:163`). Compared by tab id, not position (`pillRelease`).
        const act = pillRelease(from, row, tabRows(this.space(), panes(), this.state));
        if (act.move) run("tab.move", { id: act.move, index: act.index });
        else run("tab.select", { id: act.select });
      })
      .on_mouse_down("right", (_event, cx) => {
        cx?.stop_propagation?.();
        this.tabMenu(row);
      })
      .when(Boolean(row.icon), (el) =>
        el.child(
          row.tint
            ? svg(row.icon).size(ICON).flex_none().text_color(t.muted)
            : image(row.icon).size(ICON).flex_none(),
        ),
      )
      .child(
        div()
          .max_w(170)
          .flex_none()
          .truncate()
          .child(row.zoomed ? `${row.label} Z` : row.label),
      )
      .when(row.status === "working", (el) =>
        el.child(
          svg(SPINNER_ICON)
            .size(SPINNER)
            .flex_none()
            .text_color(t.working)
            .spin(900),
        ),
      )
      .when(row.need > 0 || row.ready > 0, (el) =>
        el.child(countsBadge(t, row.need, row.ready, line, colors)),
      )
      .when(
        !(row.need > 0 || row.ready > 0) && (row.status === "blocked" || row.status === "done"),
        (el) =>
          el.child(
            div()
              .w(6)
              .h(6)
              .flex_none()
              .rounded(3)
              .bg(fill),
          ),
      )
      .when(row.active, (el) =>
        el.child(
          div()
            .id(`close-${row.id}`)
            .flex_none()
            .cursor_pointer()
            .text_color(t.dim)
            .hover((style) => style.text_color(t.foreground))
            .on_mouse_down("left", (_event, cx) => cx?.stop_propagation?.())
            .on_click((_event, cx) => {
              cx?.stop_propagation?.();
              closeTab(row.id);
            })
            .child(svg(CLOSE_ICON).size(12)),
        ),
      );
  }

  /**
   * One side-panel button: the icon first, the word when there is room (or when
   * that stack is the one showing), then its counts.
   *
   * Shepherdr's `panelButton` (`mods/tabs-tasks/main.js:188-200`). The counts are
   * one number a button, red what needs the person and green what is ready, so a
   * button reads as a place to look rather than a decoration.
   */
  button(t, colors, button) {
    if (!button) return div();
    const roomy = this.width >= ROOMY;
    const badge = button.needs + button.ready;
    return h_flex()
      .id(`panel-${button.id}`)
      .h(24)
      .flex_none()
      .pl(5)
      .pr(roomy || button.active || badge > 0 ? 8 : 5)
      .gap(5)
      .items_center()
      .rounded(RADIUS.control)
      .text_size(TEXT.label)
      .bg(button.active ? t.selected : t.chrome)
      .text_color(button.active ? t.foreground : t.muted)
      .cursor_pointer()
      .hover((style) => style.bg(button.active ? t.selected : t.hover).text_color(t.foreground))
      // The bar is the window's drag handle (`window_drag` in the layout), so a
      // press on a control must not start a drag: it stops here.
      .on_mouse_down("left", (_event, cx) => cx?.stop_propagation?.())
      .on_click(() => this.panel(button.id))
      .when(Boolean(PANEL_ICON[button.id]), (el) =>
        el.child(svg(PANEL_ICON[button.id]).size(14).flex_none()),
      )
      .when(roomy || button.active, (el) => el.child(button.word))
      .when(badge > 0, (el) =>
        el.child(
          countsBadge(
            t,
            button.needs,
            button.ready,
            button.active ? t.selected : t.chrome,
            colors,
          ),
        ),
      );
  }
}

/** The layout node called `id`, or null. */
function find(node, id) {
  if (node?.id === id) return node;
  for (const child of node?.children ?? []) {
    const found = find(child, id);
    if (found) return found;
  }
  return null;
}
