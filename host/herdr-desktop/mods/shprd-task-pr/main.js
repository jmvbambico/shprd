// The task's pull request: when a task lands through a forge, its number, its
// state and the link a person opens.
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `mods/task-pr/main.js` (the state word in a soft tint beside the
//   number, the size of the change, the link, and a quiet line when there is
//   nothing to show)
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik
//
// What is shprd's own: nothing is asked of a forge here. shprd lands every task
// through its own pull request when the repository has one and merges locally
// when it has none, and the log already holds the number, the URL and whether it
// merged — `GET /api/state` hands all three to a client. So this view reads the
// board and never `gh`: no thirty-second poll, and nothing to look at when the
// forge is down.
//
// A local landing gets one quiet line, not an empty pane: there will never be a
// pull request for it, and a person looking for one should learn that here.

import { View, div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { shared, theme } from "herdr";

import { heldLine, adoptCache, attach, downNotice, forgetAll, onNoService, onReadError, reason, readBoard, singleFlight, syncRepo, watchSwitch } from "./lib/client.js";
import { taskById } from "./lib/board.js";
import { card as surface, cardHeader, note } from "./lib/panel.js";
import { PR_WORDS, branchLine, openUrl, prSize, taskPr } from "./lib/taskpr.js";
import { RADIUS, TEXT, tone } from "./lib/tokens.js";
import { followFeed } from "./lib/feed.js";

/** How old the branch's changes may be before they are read again, ms. */
const CHANGES_MS = 20_000;

export default class TaskPr extends View {
  init(_props, cx) {
    this.cx = cx;
    this.state = null;
    adoptCache(this);
    this.client = null;
    this.failure = null;
    this.changes = null;
    this.changesFor = null;
    // The link last copied, so its button says "Copied" until another task opens.
    this.copied = null;
    this.refresh();
    // The board comes from the window's one reader (`lib/feed.js`, D17): this pane reads
    // only when the reader's token names a board it does not hold, and on its own slow floor.
    followFeed(this, cx);
    watchSwitch(this, cx);
  }

  /** The task the panel picked, from the one shared selection. */
  /** The pane's surface, with the quiet "Reconnecting…" line under the header while a read is held (D23). */
  surf(t, kids) {
    return surface(t, heldLine(this) ? [kids[0], note(t, heldLine(this)), ...kids.slice(1)] : kids);
  }

  selected() {
    const thread = shared("tasks.thread");
    return taskById(this.state, thread?.task ?? null);
  }

  /**
   * Reads the board once; a service that restarted or went away is looked for
   * again, and the card's whole state is re-read rather than kept (M10 gate
   * bug 5).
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
        if (!onNoService(this)) {
          this.failure = downNotice();
          forgetAll(this);
        }
        cx.notify();
        return;
      }
      this.client = next.client;
      const quiet = this.failure === null && !this.holding;
      const changed = await readBoard(this);
      this.failure = null;
      // A 304 is the board this pane already draws: no repaint (D19).
      // An idle board's 304 still lets the branch's size be read again when it is
      // older than CHANGES_MS: commits land with nothing in the log moving (ND24).
      if (!changed && quiet && Date.now() - (this.changesAt ?? 0) < CHANGES_MS) return;
      await this.readChanges();
    } catch (err) {
      // A slow read keeps the client and the board; a restart is noticed by `attach` (D2, D23).
      onReadError(this, err);
    }
    cx.notify();
  }

  /**
   * The task's branch, for the size the bar shows and the base the branch line
   * ends in. A git read at the service, so it is made once per task and attempt
   * and only for a task that has a pull request.
   */
  async readChanges() {
    const task = this.selected();
    if (!this.client || !task?.pr) {
      this.changes = null;
      this.changesFor = null;
      return;
    }
    // An agent report or a status change is the log moving: the branch may have
    // new commits, so the read is made again (and not on every wake-up besides).
    const key = `${task.id}:${(task.attempts ?? []).length}:${task.status}:${task.last_status?.seq ?? 0}`;
    // A branch can gain commits with nothing in the log moving, so a read older
    // than CHANGES_MS is made again even under the same key.
    if (key === this.changesFor && Date.now() - (this.changesAt ?? 0) < CHANGES_MS) return;
    this.changesAt = Date.now();
    this.changesFor = key;
    this.changes = null;
    try {
      this.changes = await this.client.taskChanges(task.id);
    } catch {
      // The size and the base are extras: a pull request is still shown without them.
      this.changes = null;
    }
  }

  render() {
    syncRepo(this);
    const t = theme();
    const colors = tone(t);
    const task = this.selected();
    const header = cardHeader(
      t,
      h_flex()
        .gap(6)
        .items_center()
        .child(div().text_size(TEXT.body).font_medium().text_color(t.foreground).child(PR_WORDS.title))
        .when(task?.pr, (el) =>
          el.child(div().text_size(TEXT.label).text_color(t.dim).child(task.id)),
        ),
    );
    if (!task) {
      return this.surf(t, [
        header,
        note(t, this.failure ?? "No task is open."),
        note(t, "Pick one in the list; its pull request shows here."),
        div().flex_1(),
      ]);
    }
    const card_ = taskPr(task);
    if (card_.kind !== "pr") {
      return this.surf(t, [header, note(t, card_.line), div().flex_1()]);
    }
    const fill = card_.tone === "green" ? colors.green : colors.amber;
    const size = prSize(this.changes);
    const url = openUrl(card_);
    const button = (id, label, onClick) =>
      h_flex()
        .id(id)
        .h(28)
        .flex_none()
        .px(10)
        .gap(6)
        .items_center()
        .rounded(RADIUS.control)
        .border_1()
        .border_color(t.input)
        .text_size(TEXT.label)
        .text_color(t.foreground)
        .cursor_pointer()
        .hover((style) => style.bg(t.hover))
        .on_click(onClick)
        .child(label);
    return this.surf(t, [
      header,
      v_flex()
        .flex_1()
        .min_w(0)
        .p(12)
        .gap(8)
        // The bar: the state in its own tint, the number, the size of the change.
        // The service reports open or merged only, so there is no Draft or Closed.
        .child(
          h_flex()
            .gap(8)
            .items_center()
            .child(
              h_flex()
                .h(20)
                .px(8)
                .items_center()
                .rounded(RADIUS.control)
                .bg(t.raised)
                .text_size(TEXT.label)
                .font_medium()
                .text_color(fill)
                .child(card_.state),
            )
            .child(div().flex_none().font_family("JetBrains Mono").text_size(TEXT.body).text_color(t.foreground).child(card_.number))
            .when(size !== null, (el) =>
              el
                .child(div().flex_none().text_size(TEXT.label).text_color(t.muted).child(size.files))
                .child(div().flex_none().font_family("JetBrains Mono").text_size(TEXT.label).text_color(colors.green).child(size.added))
                .child(div().flex_none().font_family("JetBrains Mono").text_size(TEXT.label).text_color(colors.red).child(size.removed)),
            )
            .child(div().flex_1())
            .child(
              div()
                .flex_none()
                .text_size(TEXT.id)
                .text_color(card_.approved ? colors.green : t.dim)
                .child(card_.line),
            ),
        )
        .child(div().min_w(0).text_size(TEXT.body).font_medium().text_color(t.foreground).child(task.title ?? ""))
        .child(
          h_flex()
            .gap(6)
            .items_center()
            .text_size(TEXT.label)
            .text_color(t.muted)
            .child(div().min_w(0).truncate().font_family("JetBrains Mono").child(branchLine(card_, this.changes))),
        )
        .child(
          h_flex()
            .gap(8)
            .items_center()
            .child(
              button("task-pr-open", PR_WORDS.openOnGitHub, (_event, cx) => {
                if (url !== null) cx.open_url(url);
              }),
            )
            .child(
              button("task-pr-copy", this.copied === card_.url ? PR_WORDS.copied : PR_WORDS.copyLink, (_event, cx) => {
                if (url === null) return;
                cx.write_to_clipboard(url);
                this.copied = card_.url;
                cx.notify();
              }),
            ),
        ),
    ]);
  }
}
