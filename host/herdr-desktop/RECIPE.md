# shprd

A Herdr window for running coding agents from one board. On the left is a sidebar: your spaces (one per task, with a status glyph), the agents that are alive, and Settings. In the middle a tab bar sits over a rounded sheet: the coordinator's chat, or a task's agent, under a 30 px header that names the agent, its folder and its branch. On the right is the Tasks panel (a list, or a Graph, of every task grouped by what it needs from you), and along the bottom a status row says whether shprd is up and what needs you. You never type a command: you add tasks, read the chat, open a task's thread and press Accept.

![shprd](preview.png)

## What you see

Left to right, top to bottom. The window has no title bar (`titlebar: none`; traffic lights at 12, 16). Colours come from the Herdr theme (`chrome`, `background`, `border`, `accent`); status colours are fixed (below).

- **Sidebar**, 391 px wide (min 44, max 480; not user-resizable), `chrome` background, top to bottom:
  - `brand`, 46 px: Herdr's own `workspace-chrome` (drag area, the fold button, traffic-light room).
  - **Spaces**, weight 3, min 90 px: a "Spaces" heading with a "+"; one 30 px line a space: a mark (a coloured dot, from `#22a99a #e3814f #5b8def #8b7cf6 #3fae6a #d9649a`), the name, the space's folder dimmed under it, and a red/green count badge at the end when tasks wait. Under the open space, its tasks, one row each: a 14 px status glyph, the task id and title, and for a working task its agent and progress.
  - **Agents**, weight 2, min 120 px: one two-line row per live agent (a dot, the task or space, its role and program; under it its state and age), with a "Grouped" toggle that folds rows under their space and an "N helpers" row that folds an agent's helpers.
  - **Footer**, 97 px, a top border, three 28 px rows (a 14 px icon and a 13 px word): "Settings" (Herdr's), "shprd" (shprd's settings dialog), "Add machine".
  - Under 160 px wide the sidebar draws a compact rail (44 px; 76 on macOS).
- **Tab bar**, 46 px (the drag area): 24 px pills, one per tab of the shown space: the program's icon, the name (cut at 170 px), a spinner while it works, a count badge, a close mark on the shown pill; then a "+", and the side panel's buttons (Files, Changes, Tasks) and the window's.
- **The sheet**, `background` with 11 px corners over `chrome`, a 1 px `border` divider before the panel. Its left part (`main`) is the shown tab's panes: each pane has a 1 px `accent` focus border and a header of 30 px (12 px text, 10 px side padding): the agent's name in medium weight, its folder, its branch, then "Working…" (sky) or "Needs you" (amber) when so, and a Chat │ Terminal switch. The coordinator's chat is the first tab: a chat pane showing message bubbles (12 px radius), markdown, tool calls folded under a reply, "Show more" on long replies, and a composer at the bottom ("Message the coordinator", a model picker, a microphone, a send button).
- **Tasks panel**, 510 px wide (min 280, max 900, 1 px top and bottom padding): a header with a Tasks │ Graph switch, an amber "needs you" count badge and a green "ready" count badge, a "⋯" (Group by) and a "+" (add a task); then a "Filter tasks" box and filter chips (All, Needs decision, Working, Merging, Queued, Done) and a list of 32 px (two-line: 44 px) rows grouped "For you", then by status. The Graph view is the same board as a layered tree.
- **Status row**, 28 px, `chrome`, a top border, 12 px text, 14 px side padding, 16 px gaps: "This computer", the chip `shprd · up` (green plug; red `shprd · down`; dim `shprd · reconnecting`), the run's short name, the shown space's branch, an amber badge with "Needs you" when something waits, the last pass's failure in red (`⚠ …`) at the right, and the key hint.
- **Toasts** float at the bottom right of the work area: 360 px wide, up to 3 at a time, a coloured dot, a one-line title, a body of at most 3 lines (140 characters).
- Margins: an 8 px column right of the sheet and an 8 px row under it.

## How it behaves

Task status (the service's eight words, one table for every pane): **To do** (grey ring), **Scheduled** (grey calendar), **Queued** (grey clock), **Working** (sky blue `#5fd7ff` dark / `#0284c7` light; a pie that fills with the progress it reports), **Needs you** (amber `#f5b544` / `#e2a336`; a dot; the second line says why: "Asks you something", "Waits for your reply", "Agent stopped", "Its provider cut it off", "Only you can settle this"), **Ready** (green `#3dd68c` / `#30a46c`; a tick), **Merging** (green; a spinner), **Done** (green tick; one "N done" line until opened). Red is not a status: it is only the failure in the status row and the red count.

Agent status as a tab pill or pane header shows it: Working (sky, pie), Needs you (amber dot; Herdr's `blocked`), Finished (green tick), Idle (grey ring).

Clicks and keys:

- A task row opens that task's thread in the Tasks panel: a head (‹ Tasks, Review, and Chat · Terminal · Pull request), then the chat, the agent's terminal, a read-only stream, the pull request, or artifacts. Review opens the Accept card, a 640 × 640 dialog.
- A row's one verb at its end: Start, Retry, Stop, Accept; a refusal is written in the service's words where you pressed.
- A row in Agents opens its task's thread. A space row switches to the space; right-click opens its menu (with a close confirm). The Spaces "+" opens the New space dialog (460 × 252).
- The tab bar: drag moves a tab, the wheel steps through them, double-click renames, right-click opens the tab menu; "+" opens a 250 × 262 menu (Terminal, New task…, the programs 1–9, those this machine lacks dimmed).
- Right-click a pane header or a terminal for Split right / Split down / Zoom / Close pane. A chat pane's × asks before it ends its agent.
- The chip and the footer's "shprd" row open shprd's settings (an 860-wide dialog). The amber "Needs you" goes to the oldest waiting task's chat.
- Toasts: a task landed (green), an escalation or a question (amber), a failed gate (red), a failed pass (red). They stay 6 s (warning 10 s, error 12 s, alert 20 s); a click goes to the task; × on hover. Each event shows once.
- Keys (`keys.json`):
  - global (Shepherdr's): `alt-1`…`alt-9` `tab.select:N`; `alt-left` / `alt-right` `tab.prev` / `tab.next`; `alt-down` / `alt-up` `space.next` / `space.prev`; `alt-enter` `pane.split:right`; `alt-shift-enter` `pane.split:down`; `alt-escape` `pane.close`; `ctrl-alt-left/down/up/right` `pane.go:<direction>`.
  - `layout:shprd` (wins over `global` inside the layout): `ctrl-k` and `ctrl-shift-k` `mod.open:shprd-jump` (Jump, a 620 × 480 popup that finds the coordinator, spaces and tasks; ↑ ↓ Enter Esc); `ctrl-shift-/` and `ctrl-shift-?` `mod.open:shprd-keybinds` (every key, 560 × 620); `f2` `shprd-tabs.rename-tab`; `shift-f2` `shprd-tabs.rename-space`; `ctrl-shift-b` `layout.toggle:panel`; `ctrl-shift-a` `shprd-tabs.show-tasks`; `ctrl-shift-w` `tab.close`; `ctrl-shift-n` `shprd-tabs.new-task`; `ctrl-shift-o` `shprd-tabs.open-coordinator`; `ctrl-shift-e` `shprd-tabs.new-space` (Add a folder).
- Palette entries: "shprd: Accept task…", "shprd: Open task…", "shprd: New task…".
- Look (layout `options`): **Pane gaps** Off (default) / 4 / 8 / 12 (each gap value puts the panes on `chrome` with 11 px rounded, 1 px `border`ed panes); **Sidebar button** Fold to rail (default) / Hide; **Space marks** Dots (default) / Letters / None; **Helpers** Show (default) / Folded.

## Built from

`layouts/shprd.json`, `cloned_from` Herdr `main` 0.1.20. Root: a `row`, `background: chrome`, `terminal_padding: [14, 12]`, `titlebar: none`, `terminal_menu: shprd-menu`, `link_handlers: [shprd-link]`, `traffic_lights: [12, 16]`.

```
row root
├─ column sidebar      px 391, min 44, max 480, chrome, resizable false
│  ├─ block brand           mod workspace-chrome, px 46, window_drag
│  ├─ column sidebar-lists  resizable
│  │  ├─ block spaces       mod shprd-spaces,  weight 3, min 90
│  │  └─ block agents       mod shprd-agents,  weight 2, min 120
│  └─ block sidebar-footer  mod shprd-chrome props {footer:true}, px 97
└─ column work
   ├─ block tabs            mod shprd-tabs, px 46, window_drag
   ├─ row work-body         floating [{id toasts, mod shprd-toasts, edge bottom, align end}, {id welcome, mod shprd-welcome, edge top, align center}]
   │  ├─ row sheet          background, corners [11,11,11,11] outside chrome, divider 1 border
   │  │  ├─ block main      content {tab:"active", pane:{gap 1, background, border 1 background,
   │  │  │                  focus 1 accent, focus_lone false, veil 0.15, lone true,
   │  │  │                  header {mod shprd-pane, program_background true, height 30}}}
   │  │  └─ column panel    px 510, min 280, max 900, padding [1,0]
   │  │     └─ stack panel-body  active "tasks"
   │  │        ├─ block files    mod files {bare:true}          (Herdr's)
   │  │        ├─ block changes  mod changes {bare:true}        (Herdr's)
   │  │        └─ stack tasks    active "tasks-list"
   │  │           ├─ block tasks-list  mod shprd-tasks
   │  │           └─ column tasks-thread
   │  │              ├─ block tasks-thread-head  mod shprd-accept {head:true}, px 127
   │  │              └─ stack tasks-thread-body  active "tasks-thread-chat"
   │  │                 ├─ shprd-chat {thread:true}   ├─ {agent:"focused"} (the terminal)
   │  │                 ├─ shprd-task-view {view:"stream"}
   │  │                 ├─ shprd-task-pr
   │  │                 └─ shprd-task-view {view:"artifacts"}
   │  └─ row sheet-right-margin  px 8
   ├─ row work-bottom       px 8
   └─ block status          mod shprd-status, px 28
```

`options`: `pane_gaps` (choice, off/4/8/12, default off; each of 4, 8, 12 sets `sheet` to `{background: chrome, corners: null, gap: N, divider: null}`, `main` to `{background: chrome, content.pane: {gap: N, border {1, border}, corners {radii [11,11,11,11], outside chrome}}}` and `panel` to `{background, corners 11 outside chrome, padding 0}`), `sidebar_button` (rail/hide, default rail), `space_marks` (dots/letters/none, default dots), `helpers` (show/folded, default show).

Mods in `mods/` (every one `"place": "none"`; each has `main.js`, `mod.json`, `lib/`):

- `shprd-spaces` the sidebar's Spaces and its row menu and close confirm (also opened as an overlay). Reads `layoutOptions().space_marks`.
- `shprd-agents` the Agents list. Reads `layoutOptions().helpers`; the Grouped toggle is the command `shprd-agents.grouped`, a row's click `shprd-agents.open:<agent id>`.
- `shprd-chrome` the sidebar footer, `props.footer: true`. It also finds and starts the service (below) and publishes its state.
- `shprd-tabs` the tab bar; palette entries above; commands `shprd-tabs.rename-tab`, `rename-space`, `show-tasks`, `new-task`, `palette-accept`, `palette-open`, `palette-new`. The side panel buttons call `layout.select` then `layout.show`.
- `shprd-tasks` the Tasks panel (`title: Tasks`, focusable): list, Graph, filter chips, add-task form, Group by (For you / Space / Status), "Clear old tasks".
- `shprd-accept` (`props.head`): the thread head, and the Accept card (overlay 640 × 640).
- `shprd-chat` (`props.thread`, or `props.space: "coordinator"`): the chat (`title: Chat`, focusable).
- `shprd-task-view` (`props.view`: `stream` or `artifacts`) and `shprd-task-pr`: the thread's other views.
- `shprd-pane` the pane header; `shprd-status` the status row; `shprd-toasts` the toasts; `shprd-welcome` the centre's empty screen (SHP-13): drawn over the work area only while a shprd space has no coordinator tab and nothing of shprd's on show — the logo, "Open coordinator chat" (the service reattaches the running coordinator, or starts one), "New task" and "Add a folder", each with its live key (`Ctrl+Shift+O` / `N` / `E`). The "+" menu's *Open coordinator chat* row is the same way back.
- Overlays: `shprd-menu` (236 × 200, the tab, app and terminal menus), `shprd-new-menu` (250 × 262), `shprd-prompt` (400 × 196, Rename), `shprd-newspace` (460 × 252), `shprd-jump` (popup at top, offset 56, 620 × 480), `shprd-keybinds` (dialog, 560 × 620), `shprd-settings` (dialog, frame none, 860 × 0.92 of the window), `shprd-models` (model menu).
- `shprd-link`: `link_handlers` for a url matching `/(pull|pulls|pull-requests|merge_requests)/[0-9]+` and a file matching `[A-Z][A-Z0-9]*-[0-9]+`.
- Shipped by Herdr and used: `workspace-chrome`, `files`, `changes`, and the `machine-add` dialog (`mod.open` with `name: machine-add`).
- `mods/lib/` holds the shared modules (tokens, panel parts, menus, the service client, the change watcher, the board's and the tree's reading, and `status-table.js`, generated from shprd's own status table). Each mod carries a copy in its own `lib/` because a mod may only import files inside its own folder; `bin/sync-shared` writes them and `bin/sync-shared --check` fails on a stale copy.

Herdr functions the mods import: `agents`, `closeOverlay`, `commands`, `exec`, `focused`, `hc`, `home`, `keys`, `knownAgents`, `layout`, `layoutOptions`, `nextCommand`, `openOverlay`, `panes`, `props`, `readTextFile`, `run`, `setShared`, `shared`, `spaces`, `terminals`, `theme`, `watchFolder`, `window`. Commands run: `layout.select`, `layout.show`, `layout.hide`, `space.select`, `space.close`, `tab.select`, `tab.new`, `tab.close`, `tab.move`, `pane.focus`, `pane.split`, `pane.close`, `pane.zoom`, `terminal.kill`, `agent.focus`, `mod.open`, `app.settings`, `app.palette`, `window.minimize`, `window.maximize`, `window.close`.

Programs run: `shprd` (found on PATH or by the footer's resolver), `hc` (`hc run --bg --keep --no-parent --name <terminal> --cwd <state dir> -- /usr/bin/env PATH=… <shprd> serve`, then `hc read` / `hc kill`), `herdr-app do …` (`space.new`, `tab.close`), `git` (`rev-parse`, branch name), `open` / `xdg-open` for links, `mkdir`, `test`, `kill -0` and `ps` for liveness. Network: only the loopback service. Each repository's `shprd serve` writes `service.json` and a `token` file to its state directory; the mods read them, check `GET /api/health`, and call `http://127.0.0.1:<port>/api/…` (`state`, `changes` as a long poll, `graph`, `live-agents`, `chat`, `asks`, `action`, `agents`, `tasks`, `settings`, …) with the bearer token. A change file the service rewrites after every write wakes the panels through `watchFolder`.

Art: line icons in each mod's `icons/` (including a `shprd-mark` and the program icons).

## Watch out

- **It needs the `shprd` program installed and on PATH** (see the README's [Install](../../README.md#install) section; `shprd install herdr-desktop` copies these files into the app home). Without it the footer cannot start the service, the status chip reads `shprd · down`, and the panels have nothing to show. The mods do nothing useful alone.
- The network is reached only through that local service (loopback `127.0.0.1`). The mods read files outside their folder (the service's state directory, a repository's folder for its branch) and run the programs above; check that before adding.
- `mods/lib/` is the source: edit there, run `bin/sync-shared`, never edit a copy.
- A stack shows one child at a time and an unselected child's mod is not loaded: `layout.select` the stack first, then call into its mod (`unknown command` otherwise).
- Herdr writes a layout file back without a terminal block it cannot find; the installer puts its own file back.
- Names it assumes: the layout name `shprd`, the mod names above (the layout, `keys.json` and each mod refer to each other by them), the Herdr shipped mods `workspace-chrome`, `files`, `changes`, `machine-add`, the one service's `hc` terminal, named `shprd-service`, and `hc` and `herdr-app` on PATH inside the window.
- `keys.json`: the `global` keys are Shepherdr's Alt keys; a key the person already bound is kept, never replaced.
- Under 160 px the sidebar is a rail; the panel stops at 280 px and 900 px. There is no Autopilot switch, no dragging of spaces (the order is the board's), and no Settings tab in the panel (settings open as a dialog).
- `RECIPE.md` and `preview.png` are for the gallery: the installer does not copy them to the app home.

## Done when

- `herdr-app check` passes for each mod: `shprd-spaces`, `shprd-agents`, `shprd-chrome`, `shprd-tabs`, `shprd-tasks`, `shprd-accept`, `shprd-chat`, `shprd-task-view`, `shprd-task-pr`, `shprd-pane`, `shprd-status`, `shprd-toasts`, `shprd-welcome`, `shprd-menu`, `shprd-new-menu`, `shprd-prompt`, `shprd-newspace`, `shprd-jump`, `shprd-keybinds`, `shprd-settings`, `shprd-models`, `shprd-link` (`bin/check` runs these against a scratch app home).
- `bin/sync-shared --check` and the unit tests in `test/` pass.
- `layout.switch {"name": "shprd"}` shows the layout; `ctrl-shift-l` switches back.
- With `shprd` installed, the status row's chip reads `shprd · up` within a few seconds, and the Tasks panel lists the repository's tasks with their status glyphs.
- `ctrl-k` opens Jump and `ctrl-shift-/` lists the keys.
