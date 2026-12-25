# Third-party notices

## herdr-projects

- Project: herdr-projects
- URL: https://github.com/eliasstravik/herdr-projects
- Path: `docs/agents.md`
- Commit: a6787e1
- Used for: the per-CLI launch flag data in `data/harness/*.toml`
- License: MIT

MIT License

Copyright (c) 2026 Elias Stravik

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## Shepherdr

- Project: Shepherdr
- URL: https://github.com/eliasstravik/shepherdr
- Paths: `mods/tasks/bin/herdr_task/agents.py` (`task_status()` and the
  helpers it uses), `core/tasks.js` (`place()` and `readyWait()`),
  `mods/tasks/bin/herdr_task/queues.py` (`queue_reason()`),
  `mods/tasks/bin/herdr_task/when.py` (`starts_words()`),
  `mods/tasks/bin/herdr_task/github.py` (`pr_body()` and the merge path),
  `mods/tasks/bin/herdr_task/launch.py` (`fresh_start()`, `CLEAN_ENV`),
  `core/agents.js` (`NAMES`, the permission mode tables, `PERM_ACROSS`,
  `argvFor` and its fast-mode values),
  `mods/tasks/bin/herdr_task/settings.py` (`argv_for`, `settings_layers()`,
  `settings_for()`, `task_settings()`),
  `core/settings.js` (`ROLES`, the role pick and level resolution,
  `otherCli()`), `mods/shepherdr-settings/main.js` (the per-scope level switch
  and the rule that a value equal to the inherited one is deleted, the
  self-drawn `frame:"none"` dialog with its page list, its row anatomy — a
  title, one line about it, the value and the scope line at the right, the box
  underneath — and its stepwise controls),
  `mods/shepherdr-settings/core/settings.js` (`SECTIONS`, `LEVEL`, `TITLE`),
  `lib/ui.js` (`link`, `segmented`, `toggleSwitch`, `openSettings`),
  `mods/tasks/bin/herdr_task/provider.py` (`PROVIDER_WAITS`, `NUDGE`,
  `provider_cut`, `provider_error`),
  `mods/tasks/bin/herdr_task/takeover.py` (`backup_for`, `handover`,
  `takes_over`, `head`), `mods/tasks/bin/herdr_task/tick.py` (`retry_one`,
  `retry_pass`), `mods/tasks/bin/herdr_task/news.py` (`activity()`,
  `stall_of()`, `news_line()`, `news_state()`, `news_pass()`),
  `bin/shepherdr` (`HOOKS`), `mods/chat/ask-hook.sh`,
  `service/asks.ts`, `core/asks.js`,
  `mods/tasks/bin/herdr_task/templates.py` (`instructions()`, `OLD_WORKERS`,
  the first-use write and the upgrade of an untouched default),
  `templates/assistant.md`, `templates/worker.md`, `templates/reviewer.md`
- Commit: a3f327a (tag v3.1.34)
- Also used for: the Herdr desktop host folder in `host/herdr-desktop/` — the
  window's block tree and its measurements from `layouts/shepherdr.json`, the
  visual tokens (the text, height and radius scales, the red/green/amber status
  colours and the space marks) from `lib/ui.js`, the status glyph shapes from
  `lib/dot.js`, the status-bar, tab-bar, pane-header and footer rows from
  `mods/workspace-status-chat`, `mods/tabs-tasks`, `mods/pane-chat` and
  `mods/workspace-chrome-shepherdr`, the sidebar's rows — one 30 px line a space,
  its mark, its name and the red/green count badge at the end, the "Spaces"
  heading with its "+", the rail under 160 px, the row's right-click menu and the
  close confirm it asks in — from `mods/spaces-chat/main.js`,
  `mods/spaces-chat/sections.js`, `mods/spaces-chat/popups.js`, `core/menus.js`
  and `mods/confirm-chat/main.js`, and the split red/green badge itself (Shepherdr's
  `AttentionBadge`, `lib/ui.js`'s `countBadge`) in
  `host/herdr-desktop/mods/shprd-spaces/main.js`, the
  toast float and the numbers it follows — three at once, 360 px wide, a body cut
  at 140 characters, a dot per level, and a timeout per level with the older ones
  going first — from `mods/toasts/main.js` and `core/toasts.js`, the grouped
  two-line task rows and their second line from `mods/tasks/main.js` and
  `core/tasks.js`, the settings page's role rows, its picker button, its
  write-with-no-Save-step rule, its dialog frame, its page list and its level
  switch from `mods/shepherdr-settings/main.js`,
  `mods/shepherdr-settings/core/settings.js` and
  `mods/shepherdr-settings/settings.js`, the needs-you
  cards — a question, permission or plan as one card with its choices and the
  answer it waits on — from `mods/chat/main.js` and `core/asks.js` in
  `host/herdr-desktop/mods/{shprd-settings,shprd-chat}/main.js` and their
  `lib/{settings,asks}.js` (the cards are drawn in the chat's timeline since M11 U4), the Accept card's sections and folded Details, its
  summary rule and its Changes count line from `mods/accept-card/main.js` and
  `core/accept.js`, the task's pull-request card — the state word in a soft tint
  beside the number, and a quiet line when there is nothing — from
  `mods/task-pr/main.js`, and the task's head with its back link and switcher
  from `mods/chat/main.js`'s `head` branch, the web app's Chat screen (`web/src/agent/`: the bubbles, the show-more folding, the literal-markdown rule and the composer) from `mods/chat/main.js` and `core/chat-view.js`, the installer's
  ownership rules — own only what we wrote, never overwrite a file that is not
  ours, merge keys rather than replace them, back a change out on uninstall —
  from `bin/shepherdr` (`plan_files`, `merge_keys`) and `lib/UI.md`'s house
  rules, the window's own glyphs — the tab bar's spinner and close mark, the side
  panel's four icons and the tab, app and pane menus' row icons — copied whole
  from `mods/workspace-chrome-shepherdr/*.svg`, `mods/tasks/tasks.svg`,
  `mods/pane-chat/{split-right,split-down,zoom}.svg`,
  `mods/coordinator/rotate-ccw.svg` and `mods/keybinds/keyboard.svg` into
  `host/herdr-desktop/mods/{shprd-tabs,shprd-menu,shprd-new-menu}/icons/`, the
  status glyphs — the ring, tick, merging, queued, scheduled and dashed shapes
  and the 20 pie steps — from `mods/tasks/{circle,tick,merging,queued,scheduled,off}.svg`
  and `mods/tasks/pie/*.svg`, with the status bar's and the foot's `monitor`,
  `branch`, `plus`, `search` and `chevron-down` from
  `mods/workspace-chrome-shepherdr/`, the pane header's `unzoom` from
  `mods/pane-chat/`, all into `host/herdr-desktop/mods/shprd-tabs/icons/`, and the
  status glyph's drawing, the pane header's hover buttons and "End <agent>?"
  question and the toasts' hover × and hover pause from `lib/dot.js`,
  `mods/pane-chat/main.js` and `mods/toasts/main.js`, and the
  mod-to-service discovery — `service.json`'s port and id, the
  `/api/health` id handshake before the token is sent, bearer auth — from
  `lib/local.js`, `lib/bridge.js` and `service/main.ts`, and Jump and Keybinds —
  the find box's groups, rows and keys from `mods/jump/main.js`, the grouped
  key list and its words from `mods/keybinds/{main.js,core/keys.js}`, the
  `keys.json` bindings from `keys.json`, and the `search.svg` icon from
  `mods/workspace-chrome-shepherdr/`, and the settings window's nav icons
  `bot`, `globe` and `list-checks` from `mods/shepherdr-settings/` — in
  `host/herdr-desktop/{layouts,mods,bin}/` and `crates/shprd/src/cmd/install.rs`
- Used for: the derived task status rules in
  `crates/shprd-views/src/derived.rs`, the per-task landing workflow —
  the fresh start a new worktree branches from, the merge policy and
  pull-request path, and the per-task pull-request body — in
  `crates/shprd-git/src/{land,worktree}.rs` and `crates/shprd-views/src/pr.rs`,
  and the agent-adapter facts — the Claude and Codex permission modes and the
  cross-program map between them, where an ask hook is installed and how
  long it waits, the launch argument order and the two fast-mode values, and
  the environment strip that keeps an agent from inheriting a parent Claude
  Code session — in `data/harness/{claude,codex}.toml`,
  `crates/shprd-agents/src/{spec,asks,adapter,env}.rs`; the ask file queue and
  waiting hook — one request file, one answer, never a decision by the hook
  itself — in `crates/shprd-core/src/ask.rs` and `crates/shprd/src/cmd/ask.rs`;
  also the settings model — the layered resolution and the layer each value
  comes from, the reserved built-in roles and the keyed role table, the
  per-repository entry and the "a value equal to the inherited one is stored
  nowhere" write rule — in `crates/shprd-core/src/settings/`; and the provider
  fallback ladder — the error classes (also read in
  `crates/shprd-agents/src/exhausted.rs` to tell a spent account from a broken
  harness), the carry-on message and its waits, the record-tail reading of a
  cut, the one backup handover and its chat-tail brief — in
  `crates/shprd-watch/src/records/{mod,claude,codex,pi,sqlite}.rs`,
  `crates/shprd-watch/src/fallback.rs` and the events that record it in
  `crates/shprd-core/src/{event,state,rules}.rs`; and the role prompts — the
  shipped words per built-in role, the first-use write to
  `~/.config/shprd/prompts/`, the auto-upgrade of a file byte-identical to a
  retired default, an edit that is never overwritten, and the backup's
  takeover brief — in `data/templates/` and `crates/shprd-core/src/prompts.rs`;
  and the news a space's coordinator is told — the settle window, one line per
  change, one message per space and the re-check before sending — in
  `crates/shprd-views/src/news.rs` and `crates/shprd-server/src/news.rs`;
  and the herdr-core client — the `hello` framing switch, the request ids and
  the per-call timeout, the pending-call cap, the method and version gate with
  its refusal wording, the stream credit protocol, and the terminal event fold
  with its reset-on-`missed` discipline — in `crates/shprd-mux-hc/src/`; and the
  Herdr desktop host — terminal input sent with no `caller` so it arrives as the
  person's, the split between herdr-core for terminals and the window's own
  command line for spaces, tabs and panes, and making a space through the window
  — from `service/hub.ts` and `service/spaces.ts`, in
  `crates/shprd-mux-hc/src/host.rs`; and the chat's reading of an agent's own
  record — the line kinds each CLI keeps, the fields a message and its tool calls
  are read from, and the newest-page-then-what-it-gained shape — in
  `crates/shprd-agents/src/transcript.rs`; and the chat — the
  transcript's bubbles, markdown in a text view, "Show more" folding, the
  composer, the cards in the timeline and `literal` — in
  `host/herdr-desktop/mods/shprd-chat/` and `lib/chat.js`, and the pane header's
  Chat │ Terminal switch (`toChat`, `toTerminal`, the parked-agent label and the
  end-agent question) from `mods/pane-chat/main.js` in
  `host/herdr-desktop/mods/shprd-pane/`; and the tailnet share — the
  owner and machine name read from `status --json`, what `serve status --json`
  says about the mount, the refusal to serve where Funnel is on, never replacing
  a mount that points elsewhere, and the taken-HTTPS-port handling — from
  `service/tailscale.ts`, in `crates/shprd-remote/src/tunnel/{parse,tailscale}.rs`;
  and, added by the SHP-261 audit (each file's own header names the Shepherdr
  file and commit `a3f327a`): the tick pass and its cadence in
  `crates/shprd-core/src/tick.rs`; the agents-run-the-Shepherdr-way launch
  design in `crates/shprd-mux/src/agent.rs`; the role pick in
  `crates/shprd-agents/src/roles.rs`; the service-discovery rule in
  `crates/shprd-server/src/service.rs`; the "+" menu's start-an-agent list in
  `crates/shprd-server/src/agents.rs`; the herdr-core framing, event-address
  and placement caveats in `crates/shprd-mux-hc/src/{wire,events,placement}.rs`;
  the coordinator news typing and sign-in check cadence in
  `crates/shprd/src/cmd/{live_news,live_fallback}.rs`; the web app's
  settings pages, dropdown and model menu, status glyphs, three-column
  breakpoints, toasts numbers, graph gestures and task sheet, and chat model
  in `web/src/{settings,tasks,layout,graph,agent}/`; and the Herdr mods'
  status bar, models dropdown, chat entrances, task view, inbox watcher,
  local-service client, board line length, task PR card and Accept card in
  `host/herdr-desktop/mods/{shprd-status,shprd-models,shprd-chat,shprd-accept,lib}/`
- License: MIT

MIT License

Copyright (c) 2026 Elias Stravik

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## Kilo Code logo

- Source: https://github.com/Kilo-Org/kilocode, path `packages/kilo-docs/public/img/logo.svg`
  (the file's last change is commit 8009ffe801de0f8df251dc015b4fec201c8e5267, 2026-02-18; read
  at `main` e7ab222e8b5f065d7259568db11261080781c667 on 2026-11-28), copied unchanged to
  `host/herdr-desktop/mods/shprd-tabs/icons/kilo.svg`
- Used for: the Kilo harness icon in tabs, the Agents pane and Settings program tabs, where
  Herdr's own list of agents has none
- Where the other harness icons (Claude, Codex, Pi, OpenCode) come from: not shprd's files. They
  are Herdr's own agent icons, read at run time from `knownAgents()` (the `herdr` module) and
  mapped harness id to `{icon, tint}` by `harnessIcons()` in
  `host/herdr-desktop/mods/lib/panel.js` (copied into each mod by `bin/sync-shared`). shprd
  never copies or changes them; `OWN_HARNESS_ICONS` there adds only Kilo, and an icon Herdr
  gives always wins.
- Also copied unchanged to `web/src/assets/kilo.svg` (SHP-267), for the program icon on the web's
  tabs and agent rows. The web's Claude, Codex, OpenCode and Pi icons are plain marks drawn for
  shprd (`web/src/assets/*.svg`), not copies of Herdr's agent icons, which are Apache-2.0 only.
- License: MIT, Copyright (c) 2026 Kilo Code (Kilo-Org/kilocode `LICENSE`; the repository has no
  separate brand or trademark terms, and kilo.ai publishes none). The logo is the product's mark,
  shown only to identify Kilo (nominative use) in this open-source tool.

## Lucide icons

- Source: https://github.com/lucide-icons/lucide, icons `copy`, `eye`, `eye-off` and `qr-code`
  (plus `qr-code-off`, which is `qr-code` with the slash stroke of `eye-off` added), copied to
  `host/herdr-desktop/mods/shprd-tabs/icons/{copy,eye,eye-off,qr-code,qr-code-off}.svg`
- Used for: the copy icon on chat code blocks and the icon buttons (Reveal, Copy, Show QR) of the
  Remote tunnel link card in Settings
- License: ISC. Copyright (c) for portions of Lucide are held by Cole Bemis 2013-2022 as part of
  Feather (MIT). All other copyright (c) for Lucide are held by Lucide Contributors 2022.

  Permission to use, copy, modify, and/or distribute this software for any purpose with or without
  fee is hereby granted, provided that the above copyright notice and this permission notice appear
  in all copies.

  THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES WITH REGARD TO THIS
  SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE
  AUTHOR BE LIABLE FOR ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
  WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN ACTION OF CONTRACT,
  NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE
  OF THIS SOFTWARE.

## Dependencies shipped in the release

Everything below is a dependency, not shprd code, and keeps its own licence.
Each is MIT, Apache-2.0, BSD, ISC, Zlib, Unicode or MPL-2.0 licensed, or offered
under one of them, except where marked. The full per-package list (name, version
and SPDX expression) is `cargo metadata --locked --format-version 1` for the 291
Rust crates (all targets, dev-dependencies included, so a superset of the
binary) and the non-dev entries of `web/package-lock.json` for npm.

### Rust crates, by licence expression

| Licence | Crates |
|---|---|
| MIT OR Apache-2.0 (either order or spelling) | 190 |
| MIT | 63 |
| Zlib, ISC, BSD-3-Clause, and OR-combinations of MIT, Apache-2.0, Zlib, BSD | 21 |
| Unlicense OR MIT, 0BSD OR MIT OR Apache-2.0 (MIT option taken) | 8 |
| Apache-2.0 only (`approx`, `sync_wrapper`) | 2 |
| Apache-2.0 AND ISC (`ring`), MIT AND BSD-3-Clause (`matchit`) | 2 |
| MIT OR Apache-2.0 OR LGPL-2.1-or-later (`r-efi`; MIT option taken) | 2 |
| Apache-2.0 OR BSL-1.0 (`ryu`) | 1 |
| (MIT OR Apache-2.0) AND Unicode-3.0 | 1 |
| CDLA-Permissive-2.0 (`webpki-roots`, the CA list `ureq` ships) | 1 |

Outside the allowed set, and kept: `webpki-roots` (CDLA-Permissive-2.0, a
permissive data licence that asks the licence text travel with the data) and the
two Apache-2.0-only crates, whose licence asks the notice travel with the
binary. No GPL, AGPL, LGPL-only or proprietary dependency was found.

### npm packages in the web app (production)

| Package | Version | Licence |
|---|---|---|
| @types/trusted-types | 2.0.7 | MIT |
| @xterm/xterm | 6.0.0 | MIT |
| dompurify | 3.4.18 | MPL-2.0 OR Apache-2.0 |
| marked | 18.2.1 | MIT |
| react | 19.3.1 | MIT |
| react-dom | 19.3.1 | MIT |
| scheduler | 0.28.0 | MIT |

## Lucide icons

- Project: Lucide
- URL: https://github.com/lucide-icons/lucide
- Used for: the inline copy, check, eye, eye-off and QR icons in `web/src/icons.tsx`
- License: ISC

ISC License

Copyright (c) for portions of Lucide are held by Cole Bemis 2013-2022 as part of Feather (MIT). All other copyright (c) for Lucide are held by Lucide Contributors 2022.

Permission to use, copy, modify, and/or distribute this software for any purpose with or without fee is hereby granted, provided that the above copyright notice and this permission notice appear in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.

## LobeHub icons

- Project: LobeHub icons
- URL: https://github.com/lobehub/lobe-icons
- Used for: the agent logos in `data/program-icons/` (claude, codex, opencode, pi), as shipped with the Herdr desktop
- License: MIT

MIT License

Copyright (c) 2023 LobeHub

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
