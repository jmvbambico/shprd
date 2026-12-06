// The sidebar's footer: the three rows a person reaches for — the app's own
// settings, shprd's settings, and the service that feeds the board.
//
// - Source: <https://github.com/eliasstravik/shepherdr>
// - Paths: `mods/workspace-chrome-shepherdr/main.js` (its `footer` branch: three
//   rows of 28 px, each one a click; the middle row opens the settings window
//   with `openSettings()`)
// - Commit: `a3f327a` (tag `v3.1.34`)
// - License: MIT — Copyright (c) 2026 Elias Stravik
//
// The middle row is shprd's settings, and it opens them the way Shepherdr's
// "Shepherdr" row does: as a dialog over the window (`openSettings()` in
// `lib/panel.js`), never as a tab of the side panel. It is the only way in, which
// is why the row is the one that says what is behind it.
//
// shprd's own twist: the third row is the one shprd service. There is one for every
// repository (SHPR-77): it starts once, when this layout loads, and then keeps
// running across space switches and window restarts. Switching spaces only
// changes which repository the panels read, so the row says "service up" plus the
// repository the window shows, and the failure in one plain sentence when there
// is one. The footer also tells the service every space's folder, so a repository
// whose space is added gets its own run, tick and coordinator, and one whose space
// is closed stops being ticked. Nobody types `shprd serve`.
//
// The start is `hc run --bg`, not the app's own `exec`, and that is deliberate:
//
// * `exec` is `machine.exec`, documented "no terminal, ≤600 s, **everything it
//   starts dies with it**" (M7ef §2.3). A server started through it would be
//   killed when the call ends, and the board would go dark again a moment after
//   the click — the one failure this row exists to prevent.
// * `hc run --bg` starts a **herdr-core terminal**: it returns at once ("start it
//   and come back at once (a server, several workers)") and the program lives in
//   the core, where terminals outlive the window by design (`docs`: "Close
//   Herdr, update it, or let it crash, and your agents keep going"). Measured in
//   a private session while writing this: the call returned in 0.3 s, the
//   terminal stayed `live`, and its service answered `GET /api/health` minutes
//   later.
// * It also gives the person a place to look: the service's own stderr is in a
//   terminal called `shprd-serve`, not in a pipe nobody reads.

import { View, div } from "gpui-kit";
import { h_flex } from "gpui-base";
import { exec, hc, home, readTextFile, run, setShared, shared, spaces, theme } from "herdr";

import { everyVisible } from "./lib/visible.js";
import {
  Client,
  SERVICE_STATUS,
  SERVICE_TERMINAL,
  activeFolder,
  discover,
  lastReason,
  normalizeFolder,
  readServiceRecord,
  reason,
  resolveShprd,
  repoName,
  serviceFile,
  stateDir,
  stateHome,
  terminalName,
} from "./lib/client.js";
import { BoardReader } from "./lib/feed.js";
import { icon, openSettings } from "./lib/panel.js";
import { SPACE, TEXT } from "./lib/tokens.js";

/** How often the footer asks whether the service is up. */
const FLOOR_MS = 8000;
/** How often it looks at which space is shown and which spaces there are. */
const WATCH_MS = 1200;
/** How long a failed start waits before the footer tries again on its own. */
const RETRY_MS = 60_000;
/** How long a start waits for the service to write its record, ms. */
const UP_WAIT_MS = 12_000;
/** How long a `shprd service restart`'s `restarting` mark holds the footer's start back, s. */
const RESTARTING_FRESH_S = 60;
/** The longest one look may take before the next one is allowed, ms: a hung `exec` or `hc` must not hold `looking` for good. */
const LOOK_DEADLINE_MS = 45_000;

export default class Chrome extends View {
  init(_props, cx) {
    this.cx = cx;
    this.service = null;
    this.failure = null;
    this.starting = false;
    this.reconnecting = false;
    this.failedAt = null;
    this.folder = activeFolder();
    this.synced = "";
    this.cleaned = false;
    this.published = null;
    this.look();
    // The window's one board reader (D17): the footer is always mounted and already owns
    // the service, so it reads the board for every pane and publishes a small token
    // (`lib/feed.js`); the panes read only when that token names a board they lack.
    this.reader = new BoardReader();
    this.reader.start(cx);
    everyVisible(cx, FLOOR_MS, (cx) => this.look(cx));
    everyVisible(cx, WATCH_MS, (cx) => {
      // A switch of space is a repaint of the footer's words and, when the
      // spaces themselves changed, a word to the service: never a start.
      const folder = activeFolder();
      if ((folder ?? null) !== (this.folder ?? null)) {
        this.folder = folder;
        this.publish();
        cx.notify();
      }
      if (this.service && spaceFolders().join("\n") !== this.synced) this.sync();
    });
  }

  /**
   * Looks for the service, remembers what it found, and starts it when there is
   * none. The footer is the one owner of starting: every other panel only reads
   * the state it publishes (`downNotice`), so the window just works and nobody
   * types a command.
   */
  async check(cx = this.cx) {
    try {
      await this.inspect(cx);
    } catch (err) {
      // A look that throws must never be silent: the row says why.
      this.starting = false;
      this.service = null;
      this.failure = reason(err);
      this.publish();
      cx.notify();
    }
  }

  /** `check` fired from a timer or `init`: nothing is left unhandled. */
  look(cx = this.cx) {
    return this.check(cx).catch(() => {});
  }

  /** The look itself (see `check`). */
  async inspect(cx) {
    // One look at a time: the beat is 8 s and a start may wait 12 s, so two
    // overlapped and both published (D25).
    // A look hung on an `exec` or `hc` that never answers does not hold the flag for good: past
    // the deadline the next beat starts its own look (ND24).
    if (this.looking && Date.now() - (this.lookAt ?? 0) < LOOK_DEADLINE_MS) return;
    this.looking = true;
    this.lookAt = Date.now();
    this.lookSeq = (this.lookSeq ?? 0) + 1;
    const mine = this.lookSeq;
    try {
      await this.inspectOnce(cx);
    } finally {
      if (this.lookSeq === mine) this.looking = false;
    }
  }

  /** [`inspect`] without the single-flight guard around it. */
  async inspectOnce(cx) {
    this.folder = activeFolder();
    const before = this.service?.record.id ?? null;
    const found = await discover({ wait: (ms) => cx.sleep(ms) });
    this.reconnecting = false;
    if (found) {
      this.service = found;
      this.failure = null;
      this.failedAt = null;
    } else if (!this.starting && (await this.alive() || (await this.replacing()))) {
      // One look missed (a window in the background answers late) or a
      // `shprd service restart` is replacing the service: the recorded process is alive, or
      // being replaced, so the service is not down. The footer keeps what it
      // showed, or says "reconnecting", and neither starts nor kills anything.
      this.reconnecting = true;
      this.failure = null;
    } else {
      this.service = null;
    }
    if (this.service && this.service.record.id !== before) this.synced = "";
    // No repaint of its own: the footer's rows never change with the service, and a
    // redraw of one mod is a redraw of the window (D19). `publish` repaints the panes
    // that show the service's state, and only when it moved.
    this.publish();
    if (this.service === null && !this.reconnecting && !this.starting) {
      if (this.failedAt == null || Date.now() - this.failedAt > RETRY_MS) await this.start();
    }
    if (this.service && spaceFolders().join("\n") !== this.synced) await this.sync();
  }

  /**
   * Whether the recorded service's process is still running. A probe that could
   * not be run says nothing about the process, so it counts as running: only a
   * pid that is really gone starts a new service.
   */
  async alive() {
    const record = await readServiceRecord(serviceFile(stateDir(home(), await stateHome())));
    if (!record || !record.pid) return false;
    const probe = await exec("kill", ["-0", String(record.pid)]).catch(() => null);
    const running = probe === null || probe === undefined ? true : probe.code === 0;
    if (!running) return false;
    // A pid the OS gave to another program is not a service: a record left by a
    // crashed service whose pid was reused read as running for ever, so the
    // footer never started one and the window stayed dead (D25). The process is
    // asked what it is, in the one place that can answer.
    const what = await exec("ps", ["-o", "comm=", "-p", String(record.pid)]).catch(() => null);
    if (what === null || what === undefined) return true;
    const name = String(what.stdout ?? "").trim();
    return name === "" || /shprd/.test(name);
  }

  /**
   * Whether `shprd service restart` is replacing the service right now (it leaves a fresh
   * `restarting` file in the state directory and starts the new service itself),
   * so the footer must not start one too.
   */
  async replacing() {
    const dir = stateDir(home(), await stateHome());
    const text = await readTextFile(`${dir}/restarting`).catch(() => null);
    const at = Number.parseInt(String(text ?? "").trim(), 10);
    return Number.isFinite(at) && Date.now() / 1000 - at < RESTARTING_FRESH_S;
  }

  /**
   * Tells the service the folder of every space the window has, so each one has
   * its own run, tick and coordinator before it is ever shown, and a closed one
   * stops being ticked. A failure is not the footer's to report: the panels
   * register the space they show themselves.
   */
  async sync() {
    const folders = spaceFolders();
    const key = folders.join("\n");
    try {
      const client = new Client(this.service, { wait: (ms) => this.cx.sleep(ms) });
      await client.syncRepos(folders);
      this.synced = key;
    } catch {
      // The next look tries again.
    }
  }

  /**
   * Tells the other panels how the service is doing, only when that changed: a shared
   * write repaints every mod, and the look runs every 8 s (D19).
   */
  publish() {
    const folder = this.folder;
    const phase = this.service ? "up" : this.reconnecting ? "reconnecting" : this.starting ? "starting" : this.failure ? "failed" : "none";
    const status = {
      folder,
      repo: repoName(folder ?? ""),
      phase,
      reason: this.failure,
      port: this.service?.record.port ?? null,
    };
    const text = JSON.stringify(status);
    if (text === this.published && JSON.stringify(shared(SERVICE_STATUS) ?? null) === text) return;
    this.published = text;
    setShared(SERVICE_STATUS, status);
  }

  /**
   * Starts the one `shprd serve`.
   *
   * The command is `hc run --bg`, so the call is the *start* of a terminal and
   * not the life of the server: it answers as soon as the core has it, and the
   * process stays in the core, where terminals outlive the window. The footer then
   * waits for `service.json` itself, so what it reports is the service's own
   * answer and never this call's hope. A service that dies at once leaves its
   * words in the terminal; they are read back and shown, and the dead terminal is
   * ended so its name is free for the retry.
   *
   * The terminal is `--keep` and has one fixed name. Its folder is the service's
   * own state directory, never a repository: the service registers repositories
   * as it is told about them.
   */
  async start() {
    if (this.starting) return;
    this.starting = true;
    this.failure = null;
    this.publish();
    this.cx.notify();
    const name = SERVICE_TERMINAL;
    let launched = false; let slow = false;
    try {
      // A record whose process is alive is a service that did not answer in time
      // (busy), not one that is gone: it is left running, never killed — it
      // serves every repository, so ending it would stop them all.
      if ((await this.alive()) || (await this.replacing())) {
        this.starting = false;
        this.failure = null;
        this.publish();
        this.cx.notify();
        return;
      }
      // herdr-core starts the program with its own PATH (the one it was started
      // under, which lacks ~/.cargo/bin), so the start names `shprd` by its path
      // and hands it the PATH the person's login shell has.
      const where = await resolveShprd();
      if (!where.bin) {
        throw new Error(`shprd isn't installed where Herdr can find it (looked in ${shorten(where.looked, home())})`);
      }
      const dir = stateDir(home(), await stateHome());
      await exec("mkdir", ["-p", dir]).catch(() => null);
      // Two windows that find no record both reach here, and the second's kill
      // would end the service the first just started (D25). The record is read
      // again right before the kill, and a service that came up meanwhile is
      // the one to show rather than one to replace.
      if (await discover({ wait: (ms) => this.cx.sleep(ms) })) {
        this.starting = false;
        this.publish();
        this.cx.notify();
        return;
      }
      // Set only now: a failure before this point has started nothing, so it kills nothing (ND24).
      launched = true;
      // A kept terminal that outlived its service still holds the name.
      await hc(["kill", name]).catch(() => null);
      const answer = await hc([
        "run", "--bg", "--keep", "--no-parent", "--name", name, "--cwd", dir, "--",
        "/usr/bin/env", `PATH=${where.path}`, where.bin, "serve",
      ]);
      if (answer?.code !== 0) {
        throw new Error(firstLine(answer?.stderr) || firstLine(answer?.stdout) || `hc run answered ${answer?.code}`);
      }
      for (let waited = 0; ; waited += 500) {
        await this.cx.sleep(500);
        this.service = await discover({ wait: (ms) => this.cx.sleep(ms) });
        if (this.service) break;
        if (waited >= UP_WAIT_MS) {
          const tail = await hc(["read", name, "--lines", "30"]).catch(() => null);
          // A slow start is left running: killing it would be retried every minute and never
          // come up. The next look finds its record when it is there (ND24).
          slow = true;
          throw new Error(lastReason(tail?.stdout) || "it did not come up in time");
        }
      }
      await this.endOldTerminals();
    } catch (err) {
      this.failure = reason(err);
      this.failedAt = Date.now();
      if (launched && !slow) await hc(["kill", name]).catch(() => null);
    }
    this.starting = false;
    this.publish();
    this.cx.notify();
  }

  /**
   * Ends the terminals an earlier version ran a repository's own service in: the
   * one service stopped those services when it started, and each left a shell.
   */
  async endOldTerminals() {
    if (this.cleaned) return;
    this.cleaned = true;
    for (const folder of spaceFolders()) await hc(["kill", terminalName(folder)]).catch(() => null);
  }

  render() {
    const t = theme();
    // Shepherdr's foot: `border_t`, `pt 4 pb 8`, three 28 px rows
    // (`mods/workspace-chrome-shepherdr/main.js:59-69`).
    return div()
      .size_full()
      .v_flex()
      .px(8)
      .pt(4)
      .pb(8)
      .border_t(1)
      .border_color(t.border)
      .children(this.actions(t).map((action) => this.row(t, action)));
  }

  /**
   * The footer's rows, in order: what each one says and what its click does.
   *
   * Shepherdr's three: the app's settings, shprd's own, and Herdr's own *Add
   * machine*, which opens Herdr's `machine-add` dialog by asking for it (nothing of
   * Herdr's is copied). The service's state is not a row any more: it is a chip in
   * the bottom bar (`shprd-status`); this footer still finds and starts the
   * service and publishes its state.
   */
  actions(t) {
    return [
      { id: "settings", word: "Settings", icon: "settings", color: t.muted, onClick: () => run("app.settings") },
      { id: "shprd", word: "shprd", icon: "shprd-mark", color: t.muted, onClick: () => openSettings() },
      { id: "machine", word: "Add machine", icon: "plus", color: t.dim, onClick: () => run("mod.open", { name: "machine-add" }) },
    ];
  }

  /** One 28 px row: a 14 px line icon, then the word at 13 px. */
  row(t, action) {
    const base = h_flex()
      .id(action.id)
      .h(SPACE.sidebarRow)
      .flex_none()
      .px(8)
      .gap(8)
      .items_center()
      .rounded(8)
      .text_size(TEXT.body)
      .text_color(t.foreground)
      .hover((s) => s.bg(t.hover));
    const live = action.onClick ? base.cursor_pointer().on_click(action.onClick) : base;
    return live.child(icon(action.icon, 14, action.color)).child(action.word);
  }
}

/**
 * The folder of every space the window has, one each, in a stable order. The
 * folder is sent as the window names it: the service compares it with the spaces'
 * own folders to adopt the one that is already there (SHPR-65), so a symlink
 * prefix must not be rewritten.
 */
function spaceFolders() {
  const seen = new Map();
  try {
    for (const space of spaces() ?? []) {
      // A space on another machine (`machine` set) has a folder there, not here:
      // sending it would register a remote folder as a local repository.
      if (space?.machine) continue;
      const raw = space?.folder ? String(space.folder) : "";
      const key = normalizeFolder(raw);
      if (key && !seen.has(key)) seen.set(key, raw.replace(/\/+$/, ""));
    }
  } catch {
    // no spaces to list: nothing to tell the service.
  }
  return [...seen.entries()].sort(([a], [b]) => (a < b ? -1 : 1)).map(([, raw]) => raw);
}

/** Directories for a sentence: the home folder as `~`, a few of them. */
function shorten(dirs, base) {
  const home = String(base ?? "").replace(/\/+$/, "");
  const names = dirs.map((dir) => (home && dir.startsWith(`${home}/`) ? `~${dir.slice(home.length)}` : dir));
  return names.length > 4 ? `${names.slice(0, 4).join(", ")} and ${names.length - 4} more` : names.join(", ");
}

/** The first line of what a command said, or an empty string. */
function firstLine(text) {
  return String(text ?? "").split("\n")[0].trim();
}
