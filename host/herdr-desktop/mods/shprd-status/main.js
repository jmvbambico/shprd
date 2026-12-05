// The status bar: which run this window is showing, how the board stands word by
// word, the last pass's failure when there is one, and whether the service is up.
//
// It is the most faithfully portable mod in Shepherdr (M7b §4.2), and this is the
// same shape: the machine or run at the left, a *Needs you* badge when something
// does, and the palette hint at the right from the binding the app really has.
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `mods/workspace-status-chat/main.js` (the shown space at the left, the
//   amber needs-you count, the palette key built from `keys()`), `core/tasks.js`
//   (`STATUS`, the words a count is named by)
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik
//
// It reads the service, not Herdr's own space list: in shprd a space is a task,
// and what a person needs on this line is how the *run* is doing. Without a
// service it says so in words and never pretends a run is idle; a run whose last
// pass failed says which step, because a bar that hid it would leave a stuck run
// looking like an idle one.

import { View, div } from "gpui-kit";
import { h_flex } from "gpui-base";
import { keys, run, shared, spaces, theme, window } from "herdr";

import { SEND_PROBLEM, SERVICE_STATUS, activeFolder, adoptCache, attach, downNotice, forgetAll, gitBranch, normalizeFolder, onNoService, onReadError, reason, readBoard, singleFlight, syncRepo, watchSwitch } from "./lib/client.js";
import { counts, lastFailure, runShort, since } from "./lib/board.js";
import { needTask } from "./lib/asks.js";
import { badge, countBadge, icon, openNeeds, openSettings } from "./lib/panel.js";
import { RADIUS, TEXT, tone } from "./lib/tokens.js";
import { followFeed } from "./lib/feed.js";

/** How often the bar looks at the shown folder's git branch (a file read, no request), ms. */
const BRANCH_MS = 5000;
/**
 * How wide the last pass's failure may be: one line of it, cut, never wider.
 *
 * The bar is as wide as a laptop window, and its counts and the palette hint
 * both come first: the failure gets what is left, and the words it cannot fit are
 * on the toast and in `shprd status`.
 */
const FAILURE_W = 200;
/** How often the bar asks whether a tunnel is on (ms). */
const TUNNEL_EVERY_MS = 15_000;
/** How often the status row asks whether a newer release is known (the service itself checks once a day). */
const UPDATES_EVERY_MS = 5 * 60_000;

export default class Status extends View {
  init(_props, cx) {
    this.state = null;
    adoptCache(this);
    this.failure = null;
    this.service = null;
    this.client = null;
    this.cx = cx;
    this.branch = null;
    this.refresh();
    // The board comes from the window's one reader (`lib/feed.js`, D17): this bar reads
    // only when the reader's token names a board it does not hold, and on its own slow floor.
    followFeed(this, cx);
    watchSwitch(this, cx);
    // The branch is a file of the folder's own, not the service's: it keeps its own beat.
    cx.timer.every(BRANCH_MS, (cx) => {
      const was = this.branch;
      this.readBranch().then(() => {
        if (this.branch !== was) cx.notify();
      });
    });
  }

  /**
   * Reads the board once, or records why it could not.
   *
   * A service that restarted is noticed before the read (`attach` compares the
   * id in `service.json` with this bar's client) and the bar re-reads the whole
   * board rather than keeping the old counts; a read that answers nothing is a
   * failure, not a board to keep painting (M10 gate bug 5).
   */
  refresh(cx = this.cx) {
    // One read at a time: a refresh asked for while another runs is folded into
    // one more run after it, never started beside it.
    return singleFlight(this, () => this.readOnce(cx));
  }

  /**
   * The shown repository's branch: Herdr's own answer when it has one, else the
   * repository's `.git/HEAD`, so a space Herdr did not detect still shows it.
   */
  async readBranch() {
    // `spaces()` may answer nothing (no Herdr window yet): an unguarded `find`
    // threw on every refresh, and the pane's own read never ran (D16).
    const given = (spaces() ?? []).find((space) => space?.active)?.branch;
    if (given) {
      this.branch = given;
      return;
    }
    const folder = activeFolder();
    this.branch = folder ? await gitBranch(folder).catch(() => null) : null;
  }

  /**
   * Whether a tunnel is on, read at most every 15 s. Only that one fact is kept:
   * the link and its QR in the answer are never stored here. A failed read keeps
   * the last answer. Answers whether the fact changed.
   */
  async readTunnel() {
    const now = Date.now();
    if (now - (this.tunnelAt ?? 0) < TUNNEL_EVERY_MS) return false;
    this.tunnelAt = now;
    const was = this.tunnelOn === true;
    try {
      const status = await this.client.call("GET", "/api/tunnels", { strict: true });
      this.tunnelOn = status?.on === true;
    } catch {
      // Not known now: the last answer stands.
    }
    return (this.tunnelOn === true) !== was;
  }

  /**
   * The newer release the service knows of, read at most every five minutes: only
   * its version is kept, for the row's hint. A failed read keeps the last answer.
   * Answers whether the hint changed.
   */
  async readUpdates() {
    const now = Date.now();
    if (now - (this.updatesAt ?? 0) < UPDATES_EVERY_MS) return false;
    this.updatesAt = now;
    const was = this.updateHint ?? null;
    try {
      const view = await this.client.call("GET", "/api/updates", { strict: true });
      this.updateHint = view?.available === true && view.latest ? String(view.latest) : null;
    } catch {
      // Not known now: the last answer stands.
    }
    return (this.updateHint ?? null) !== was;
  }

  /** One read of the service and one repaint; [`refresh`] is what callers use. */
  async readOnce(cx) {
    await this.readBranch();
    try {
      const next = await attach(this.client, { wait: (ms) => cx.sleep(ms) });
      if (!next.client) {
        // A service being replaced is not "down" for the first minute: the bar keeps its
        // last word and the board it read (D23).
        if (!onNoService(this)) {
          this.service = null;
          forgetAll(this);
          this.failure = downNotice();
        }
        cx.notify();
        return;
      }
      this.client = next.client;
      this.service = this.client.record;
      const quiet = this.failure === null && !this.holding;
      const changed = await readBoard(this);
      const tunnelMoved = (await this.readTunnel()) || (await this.readUpdates());
      this.failure = null;
      // A 304 is the board this pane already draws: no repaint (D19).
      if (!changed && quiet && !tunnelMoved) return;
    } catch (err) {
      // A slow read keeps the client and the board; a restart is noticed by `attach` (D2, D23).
      if (!onReadError(this, err)) this.service = null;
    }
    cx.notify();
  }

  /**
   * The palette key as actually bound, not a hardcoded one.
   *
   * `keys()` is the app's own answer, and on this build it lists the bindings the
   * keymap file holds — never the palette's own default, which the app keeps
   * inside itself. So the hint shows the key when a person bound one and the word
   * alone when they did not: "Commands" is what the click does, and a guessed
   * glyph would be a key that may not work.
   */
  hint() {
    const mac = window()?.platform === "macos";
    const mod = {
      cmd: mac ? "⌘" : "Ctrl+",
      ctrl: mac ? "⌃" : "Ctrl+",
      shift: mac ? "⇧" : "Shift+",
      alt: mac ? "⌥" : "Alt+",
      option: mac ? "⌥" : "Alt+",
    };
    const found = keys().find((key) => key.section === "global" && key.action === "app.palette");
    const parts =
      found && found.keys.endsWith("--")
        ? [...found.keys.slice(0, -2).split("-"), "-"]
        : found?.keys.split("-");
    const key = parts && parts.map((part) => mod[part.toLowerCase()] ?? part.toUpperCase()).join("");
    return key ? `${key}  Commands` : "Commands";
  }

  /** Opens the oldest waiting item at its card. */
  async goToNeed() {
    // The asks come from their own endpoint, not the board: read them now so an
    // ask that is the oldest waiting item is not skipped. A failed read falls
    // back to what the board alone lists.
    let asks = null;
    try {
      asks = (await this.client?.asks()) ?? null;
    } catch {
      asks = null;
    }
    openNeeds(needTask(this.state, asks));
  }

  /** An icon and its words, as Shepherdr's bar writes a machine and a branch. */
  label(t, name, text, color) {
    return h_flex()
      .flex_none()
      .gap(6)
      .items_center()
      .child(icon(name, 14, t.muted))
      .child(div().text_color(color ?? t.muted).child(text));
  }

  /**
   * The service's one chip: `shprd · up`, or red `shprd · down` (the reason it is
   * down is on the board panes and in `shprd status`). A chat line that could not be sent says so here in red while the
   * service is up. Clicking opens shprd's settings; the footer mod is what finds
   * and starts the service.
   */
  chip(t, colors, ownLive) {
    // One source for the service's state: the footer's `service.status` phase. The bar's own read
    // is only the fallback while the footer has published nothing (D50).
    const phase = shared(SERVICE_STATUS)?.phase;
    const live = phase === "up" ? true : phase === "reconnecting" || phase === "starting" || phase === "failed" ? false : ownLive;
    const problem = shared(SEND_PROBLEM);
    const stuck =
      live && problem?.text && normalizeFolder(problem.folder ?? "") === normalizeFolder(activeFolder() ?? "") ? String(problem.text).slice(0, 140) : null;
    // The footer owns the service's state (`service.status`): a service it is bringing back is
    // reconnecting, not down (D23).
    const reconnecting = !live && ["reconnecting", "starting"].includes(shared(SERVICE_STATUS)?.phase);
    const bad = Boolean(stuck) || (!live && !reconnecting);
    const hue = reconnecting && !stuck ? t.dim : bad ? colors.red : colors.green;
    const word = stuck ?? (live ? "shprd · up" : reconnecting ? "shprd · reconnecting" : "shprd · down");
    return h_flex()
      .id("status-service")
      .flex_none()
      .gap(6)
      .items_center()
      .px(6)
      .h(20)
      .rounded(RADIUS.control)
      .cursor_pointer()
      .hover((style) => style.bg(t.hover))
      .on_click(() => openSettings())
      // The plug the sidebar's old footer row wore, coloured with the state.
      .child(icon("plug", 14, hue))
      .child(div().text_color(hue).child(word));
  }

  /** A globe and "Tunnel on" while a tunnel is up; a click opens Settings › Remote. Never the link. */
  tunnelChip(t, colors) {
    return h_flex()
      .id("status-tunnel")
      .flex_none()
      .gap(6)
      .items_center()
      .px(6)
      .h(20)
      .rounded(RADIUS.control)
      .cursor_pointer()
      .hover((style) => style.bg(t.hover))
      .on_click(() => openSettings({ page: "remote" }))
      .child(icon("globe", 14, colors.green))
      .child(div().text_color(colors.green).child("Tunnel on"));
  }

  /** "shprd 0.2.0 available" in amber while a newer release is out; a click opens Settings › Updates. */
  updateChip(t, colors) {
    return h_flex()
      .id("status-update")
      .flex_none()
      .gap(6)
      .items_center()
      .px(6)
      .h(20)
      .rounded(RADIUS.control)
      .cursor_pointer()
      .hover((style) => style.bg(t.hover))
      .on_click(() => openSettings({ page: "updates" }))
      .child(icon("zap", 14, colors.amber))
      .child(div().text_color(colors.amber).child(`shprd ${this.updateHint} available`));
  }

  render() {
    syncRepo(this);
    const t = theme();
    const colors = tone(t);
    const live = this.service !== null;
    const failure = this.failure ?? this.holding ?? lastFailure(this.state);
    const need = counts(this.state).needs;
    const branch = spaces().find((space) => space.active)?.branch || this.branch;
    // Shepherdr's bar (`mods/workspace-status-chat/main.js:37-44`): the machine,
    // the shown space's branch, the amber badge and "Needs you", then the key hint.
    // shprd adds the run beside the machine and the service's state when it is
    // down; the failure line stays.
    return h_flex()
      .size_full()
      .px(14)
      .gap(16)
      .items_center()
      .bg(t.chrome)
      .border_t(1)
      .border_color(t.border)
      .text_size(TEXT.label)
      .text_color(t.muted)
      .child(this.label(t, "monitor", "This computer"))
      .child(this.chip(t, colors, live))
      .when(live && this.tunnelOn === true, (el) => el.child(this.tunnelChip(t, colors)))
      .when(live && Boolean(this.updateHint), (el) => el.child(this.updateChip(t, colors)))
      // Left to right: the machine, the service, the run, the branch (the
      // maintainer's layout, 2026-11-29), so what a person reads sits together.
      .when(live && Boolean(this.state), (el) =>
        el.child(div().flex_none().text_color(t.foreground).child(this.failure ?? runShort(this.state))),
      )
      .when(Boolean(branch), (el) => el.child(this.label(t, "branch", branch)))
      .when(live && need > 0, (el) =>
        el.child(
          h_flex()
            .id("status-needs")
            .flex_none()
            .gap(6)
            .items_center()
            .px(6)
            .h(20)
            .rounded(RADIUS.control)
            .cursor_pointer()
            .hover((style) => style.bg(t.hover).text_color(t.foreground))
            // Takes you to the oldest waiting item: its task's chat, or the
            // coordinator's for a decision of the whole run.
            .on_click(() => this.goToNeed())
            .child(badge(t, countBadge(need), colors.amber, colors.on))
            .child(div().child("Needs you")),
        ),
      )
      .child(div().flex_1())
      // The last pass's failure sits at the right, before the key hint and never
      // instead of it: it has a width of its own and is cut inside it, so a long
      // error cannot push the way out of the window off the edge.
      .when(failure !== null && live, (el) =>
        el.child(
          h_flex()
            .flex_none()
            .w(FAILURE_W)
            .gap(6)
            .items_center()
            .overflow_hidden()
            .child(
              div()
                .flex_1()
                .min_w(0)
                .truncate()
                .text_color(colors.red)
                .child(`⚠ ${failure}`),
            )
            .when(this.state?.last_tick?.at_ms, (inner) =>
              inner.child(
                div()
                  .flex_none()
                  .text_size(TEXT.id)
                  .text_color(t.dim)
                  .child(since(this.state.last_tick.at_ms)),
              ),
            ),
        ),
      )
      .child(
        div()
          .id("palette")
          .px(6)
          .h(20)
          .flex_none()
          .flex()
          .items_center()
          .rounded(RADIUS.control)
          .text_color(t.dim)
          .cursor_pointer()
          .hover((style) => style.bg(t.hover).text_color(t.foreground))
          .on_click(() => run("app.palette"))
          .child(this.hint()),
      );
  }
}
