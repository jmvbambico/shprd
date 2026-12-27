<h1><img src="assets/icon.png" height="32" valign="middle"> shprd</h1>

A shepherd for your coding agents: plan, delegate, review and land, from your desktop, terminal or phone.

<p align="center">
  <img src="assets/banner.png" alt="shprd: plan, delegate, review, land" width="850">
</p>

**shprd** (*shepherd*) runs a flock of coding agents on your repositories. You
talk to one coordinator. It turns what you ask for into tasks, and each task
gets its own worker in its own git worktree. A reviewer from a different vendor
judges every change against the task's acceptance criteria. When the checks
pass, shprd lands the work through a pull request, and nothing reaches your
main branch until you accept it.

It works with the agent CLIs you already have (Claude Code, Codex, OpenCode,
Kilo, Pi). The first release ships as a **Herdr desktop plugin**: shprd's own
layout and mods inside the [Herdr](https://herdr.dev) desktop app, with a **web
app** for your phone or any browser. Terminal hosts (herdr TUI, Rex, tuios)
follow; see the [Roadmap](#roadmap).

[![Status](https://img.shields.io/badge/status-pre--alpha-orange)](#status)
[![Herdr desktop](https://img.shields.io/badge/desktop-herdr-6b5bd6)](https://herdr.dev)
[![Roadmap](https://img.shields.io/badge/roadmap-herdr%20TUI%20·%20Rex%20·%20tuios-2f8f83)](#roadmap)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

```
shprd install herdr-desktop   # put shprd's layout into the Herdr desktop app
# open Herdr, switch to the "shprd" layout (ctrl-shift-l), then
# Spaces › + › pick a repository, and say what you want in the chat
```

Full steps: [Install](#install).

> **Status:** early release. The service, the Herdr desktop layout and the web
> app are built and in use; expect rough edges. See [Status](#status).

---

## Install

shprd is one program, `shprd`, plus a small set of files for the app you run it
in. The current release supports the **Herdr desktop app**; the other hosts are listed
below with where they stand.

### Platform support

| Platform | Release build | Homebrew | Install script | Download | Auto-update | Hosts that work there |
|---|---|---|---|---|---|---|
| macOS, Apple silicon | yes (`aarch64-apple-darwin`) | yes | yes | yes (tarball + `SHA256SUMS`) | yes (Homebrew and script installs; a hand-unpacked download does not; off by default) | Herdr desktop (supported); herdr TUI (built, not released) |
| macOS, Intel | yes (`x86_64-apple-darwin`) | yes | yes | yes | yes (same) | Herdr desktop (supported); herdr TUI (built, not released) |
| Linux, x86_64 | yes (`x86_64-unknown-linux-gnu`, glibc 2.35+) | no (formula is macOS only) | yes | yes | yes for script installs (a hand-unpacked download does not); Homebrew on Linux is not supported | herdr TUI (built, not released); Herdr desktop on Linux: not confirmed |
| Linux, aarch64 | yes (`aarch64-unknown-linux-gnu`, glibc 2.35+) | no (formula is macOS only) | yes | yes | yes for script installs (a hand-unpacked download does not); Homebrew on Linux is not supported | herdr TUI (built, not released); Herdr desktop on Linux: not confirmed |
| Windows | **not supported yet** | no | no | no | no | none |

Windows: shprd does not build there yet (C dependencies and Unix-only code; see [docs/release.md](docs/release.md#windows) for the blockers). Rex and tuios are planned hosts with no release on any platform. A `cargo install` or source build works wherever the code builds but never updates itself.

| Host | Status | Jump to |
|---|---|---|
| Herdr desktop | **supported** | [Herdr desktop](#herdr-desktop) |
| herdr TUI | built, not released yet | [herdr TUI](#herdr-tui-coming-later) |
| Rex | planned | [Rex](#rex-planned) |
| tuios | planned | [tuios](#tuios-planned) |

### Before you start (every host)

- **A supported platform** from the [table above](#platform-support): macOS (Apple silicon or Intel) for the Herdr desktop app; Linux (x86_64, aarch64) installs the program with the install script.
- **git**, and the **GitHub CLI** (`gh`) signed in with `gh auth login`: shprd
  opens and merges pull requests through it.
- **At least two agent CLIs from different vendors**, installed and signed in,
  so the reviewer is never the worker's vendor: [Claude Code](https://docs.anthropic.com/claude-code),
  [Codex](https://github.com/openai/codex), [OpenCode](https://opencode.ai),
  [Kilo](https://kilocode.ai) or [Pi](https://github.com/badlogic/pi-mono).
  `shprd roster` lists what it finds and whether each is signed in.

### 1. Get `shprd`

There are three ways to install. Homebrew and the install script update
themselves (see [Updating](#updating)); a manual download does not.

**1. Homebrew.** The formula lives in this repo, so tap it by URL:

```
brew tap jmvbambico/shprd https://github.com/jmvbambico/shprd
brew trust jmvbambico/shprd
brew install shprd
```

Current Homebrew asks before it loads formulae from taps it does not ship, so
`brew trust` is needed once; without it `brew install` refuses with "untrusted tap".

**2. The install script** (macOS and Linux, no root). It picks the build for
your OS and CPU, checks it against the release's `SHA256SUMS`, and installs
`shprd` and `shprd-tui` into `~/.local/bin` (set `SHPRD_INSTALL_DIR` to change
it; add that folder to your `PATH` if it is not there):

```
curl -fsSL https://github.com/jmvbambico/shprd/releases/latest/download/install.sh | sh
```

It refuses to replace a `shprd` it did not install (from Homebrew or `cargo
install`) and tells you how to remove that one first. To read it before you run
it, open [`scripts/install.sh`](scripts/install.sh); `SHPRD_VERSION=0.1.20`
installs a given version.

Building from source is for contributors: you need [rustup](https://rustup.rs)
and Node 24 (what CI builds the web app with; Vite 7 needs at least 20.19):

```
git clone https://github.com/jmvbambico/shprd
cd shprd
(cd web && npm ci && npm run build)          # the web app the binary embeds
cargo install --path crates/shprd --locked   # rust-toolchain.toml picks the Rust version
```

**3. Download.** Take the tarball for your platform from the
[releases page](https://github.com/jmvbambico/shprd/releases), check it against
`SHA256SUMS`, and unpack `shprd` and `shprd-tui` onto your `PATH`. It has no
install receipt, so it never updates itself: download the next release to
upgrade.

A source build does not update itself: pull and run the `cargo install` step again.

Then check the machine:

```
shprd --version
shprd doctor                 # CLIs, sign-ins, git, gh; says what to fix
```

### Herdr desktop

1. **Install Herdr** from [herdr.dev](https://herdr.dev) (desktop 0.1.20 or
   newer; it brings `herdr-core` 0.9.5 or newer) and open it once.
2. **Add shprd's layout and mods** to it:

   ```
   shprd install herdr-desktop --dry-run   # see what it will write
   shprd install herdr-desktop
   ```

   It writes only into Herdr's folder (`~/.config/herdr-app`, or
   `$HERDR_APP_HOME`), keeps a manifest of exactly what it wrote, never
   overwrites a file or key binding of yours (it stops and names the clash
   instead), and `--uninstall` takes back exactly those files.
3. **Switch the layout:** in Herdr press `ctrl-shift-l` and pick
   **shprd**. The footer starts the shprd service for you; nobody types
   `shprd serve`.
4. **Add a space:** Spaces › **+** › choose the repository's folder (a git
   repository with a GitHub remote). shprd prepares it and starts the
   coordinator in the space's chat.
5. **Pick your agents:** footer › **shprd** › Settings › Agents: the
   coordinator, the workers and the reviewer (a different vendor from the
   workers), with model, effort and access per role, for every repository or
   just this one. Settings › Look has the layout options (pane gaps, space
   marks).
6. **Accept works as soon as you are in the desktop**: no password needed. Set
   a **login password** only for the web app and phone (footer › **shprd** ›
   Settings › Remote), or inline from the Accept card there.

7. **Ask for something** in the chat. Tasks appear in the Tasks panel; when one
   is ready, review it and press **Accept**.

**Removing:** `shprd install herdr-desktop --uninstall`.

#### Updating

- **Upgrade the program:** Homebrew and script installs update themselves (below); by
  hand, `brew upgrade shprd`, or run the install script again.
- **The layout follows by itself.** After an upgrade the Herdr layout and mods
  are brought up to the running version, keeping your edits; you do not need to
  run `shprd install herdr-desktop` again. If it ever looks stale, running it
  again is safe: it upgrades only the files it owns.
- **Settings › Updates** shows the installed version, what is new and **Check
  now**. **Auto-update** is **off by default**: while it is off, shprd only tells
  you a release is waiting. Turn it on and shprd upgrades itself (Homebrew
  and install-script installs) when no task is working. It is set on the desktop, not from
  the web app.

#### Phone and browser (optional)

The web app shows the same board, chat and Accept from anywhere, behind the
login password (step 6):

```
shprd web up                # this machine's local network IP by default; or --tunnel cloudflared|ngrok|tailscale|tunnl
shprd web status --show-url
shprd web down
```

`shprd web sessions` lists signed-in browsers and `--revoke` ends one.

### herdr TUI *(coming later)*

Built and used, not released yet. When it ships:

1. Install [herdr](https://herdr.dev) 0.9.5 or newer.
2. Put `shprd` and `shprd-tui` (the terminal client the panes run) on your
   `PATH`, in the same folder.
3. Run `shprd setup`. It refuses with a clear line if `shprd-tui` is not on
   `PATH`; `--dry-run` shows the same line and the change first. Otherwise it
   links the shprd plugin into herdr and binds its keys between `# >>> shprd`
   and `# <<< shprd` markers in herdr's `config.toml`.
4. In herdr: `prefix+t` Tasks, `prefix+c` Chat, `prefix+q` Asks, `prefix+S`
   Settings. Each opens a pane running `shprd-tui <view>`.

Remote access through the shprd web app or herdr-mobile-relay.

### Rex *(planned)*

Waits on Rex's public plugin/block API. First a Lua action that opens shprd's
board in a Rex block, then native blocks. Remote access through the shprd web
app or a Rex server over ssh / Tailscale.

### tuios *(planned)*

The last host: one tuios session per repository, windows per agent; remote
access through the shprd web app, tuios-web or SSH.

### Troubleshooting

| Symptom | Try |
|---|---|
| The **shprd** layout is missing in Herdr | run `shprd install herdr-desktop` again; it also puts back a layout Herdr pruned |
| The install stops on a clash | a file or key it wants is yours; it names each one and writes nothing; move it aside or keep yours |
| The footer says the service did not answer | `shprd doctor`, then reopen the space |
| Accept from the web asks for a password you never set | the Accept card offers to set it right there; on the desktop Accept needs none |
| An agent shows as not signed in | sign in with that CLI, then `shprd roster` |

## What it does

- **One chat, many agents.** Tell the coordinator what you want. It plans the
  work into tasks with acceptance criteria and dependencies, and starts a
  worker per task, up to the number you allow at once.
- **Isolated by default.** Every task runs in its own worktree and branch, in
  its own tab. Nothing an agent does touches your checkout.
- **Review you can trust.** Workers hand in with proof (check results, and
  screenshots for visible changes). A reviewer from a *different vendor* reads
  the diff and the contract and decides. Whether work may land is decided by
  rules, not by a model's mood.
- **You stay in charge.** Accept, Reopen, Drop and Override are yours, guarded
  by your Herdr window (no password) or your login password (web). Changes to protected paths are flagged before you
  accept.
- **Strays come back.** When an agent runs out of quota, stalls or exits,
  shprd notices, keeps its work and hands the task to the next agent in line.
- **Lands cleanly.** Each task lands through its own pull request once its
  checks pass, and the run goes to `main` as one pull request you merge.
- **Tidies up.** shprd only touches the branches, worktrees and tabs it made,
  and archives before it deletes.

## Where you use it

| Surface | What you get |
|---|---|
| **Herdr desktop app** | shprd's own layout: spaces per repository, the coordinator chat, a Tasks and Graph panel, task tabs with chat, terminal, changes and pull request, Accept cards, Settings (agents, tasks, prompts, remote, look). |
| **Web app** | The same board, chat and Accept flow in any browser or on your phone, through a tunnel you start, behind a login password. |
| **Terminal** *(coming later)* | herdr TUI, Rex or tuios: one workspace per repository, one tab per agent, chords for the common moves, `shprd status` and `shprd brief` for everything else. |

All three read the same service and the same event log, so what you see in one
is what you see in the others.

## How it works

```
 you ─► chat ─► ★ coordinator CLI ─ shprd agent … ─►  engine (event log)
                                                        │  starts, watches, hands off
                      ● workers ◄────────────────────────┤
                      ◇ reviewer ◄───────────────────────┘
 desktop · web · terminal  ◄──  shprd serve (API)  ◄──  folded state, PR bodies, graph
```

- **The engine owns the truth.** Every action is an event in an append-only
  log. Status, the task graph, the PR body and every card are rendered from it
  by code; no agent writes status by hand.
- **Agents only act through verbs** (`shprd agent task|spawn|report|gate|escalate`).
  The engine checks each one and refuses illegal moves.
- **One service per machine** (`shprd serve`) serves every repository to the
  desktop, the web app and the terminal views.

### Roles

| | Role | Does |
|---|---|---|
| ★ | **Coordinator** | talks to you, plans tasks, starts workers |
| ● | **Worker** | builds one task in its own worktree and proves it |
| ◇ | **Reviewer** | judges the diff against the task's contract; never edits |

Roles are configurable per repository: which CLI, which model, effort and
access, with fallbacks when one runs dry.

## Supported agents

| CLI | Coordinator | Worker | Reviewer |
|---|---|---|---|
| Claude Code (`claude`) | ✓ | ✓ | ✓ |
| Codex (`codex`) | ✓ | ✓ | ✓ |
| OpenCode (`opencode`) | ✓ | ✓ | ✓ |
| Kilo (`kilo`) | ✓ | ✓ | ✓ |
| Pi (`pi`) | ✓ | ✓ | ✓ |

## Hosts

| Host | Version | Remote | Ships in |
|---|---|---|---|
| [Herdr desktop](https://herdr.dev) (plugin) | ≥ 0.1.20 (herdr-core ≥ 0.9.5) | shprd web app | **supported** |
| [herdr](https://herdr.dev) TUI | ≥ 0.9.5 | shprd web app, herdr-mobile-relay | built; released later |
| Rex | when its plugin/block API is public | shprd web app, Rex server over ssh / Tailscale | planned |
| [tuios](https://github.com/Gaurav-Gosain/tuios) | ≥ 0.10 | shprd web app, tuios-web / SSH | planned, last |

## Commands

| Command | Does |
|---|---|
| `shprd roster` | the agent CLIs installed here, their version and sign-in state |
| `shprd` / `shprd status` | where every task stands, and what needs you |
| `shprd brief` | a short summary any agent can resume from |
| `shprd serve` | the service the desktop and web app talk to (the desktop starts it) |
| `shprd install herdr-desktop` | put shprd's layout and mods into the Herdr desktop app (`--uninstall` takes them out) |
| `shprd setup` | link shprd into the herdr TUI and bind its keys |
| `shprd web password set` / `shprd web up` / `shprd web down` | set the login password; open or close a tunnel for the web app |
| `shprd settings` / `shprd prompts` | roles, workflow keys and the prompts roles start with |
| `shprd land` / `shprd approve` | land ready work; approve where your forge needs it |
| `shprd drop` / `shprd janitor` | drop a task you decided against; clean up what shprd made |
| `shprd doctor` | check CLIs, sign-ins, host, git and gh |

Full list: [docs/commands.md](docs/commands.md).

## Status

| Area | State |
|---|---|
| Engine, review gate, landing | available |
| Herdr desktop layout and mods | available |
| Web app and remote login | available |
| herdr TUI | built; released later, with Linux binaries |
| Rex, tuios | planned |

## Roadmap

- **herdr TUI:** the terminal host released and documented, with Linux binaries.
- **Cross-machine:** a second Mac through Herdr desktop's Add machine, and one coordinator filing work on another Mac's board. Built only if they hold up.
- **Rex:** a host once Rex's plugin/block API is public.
- **tuios:** a host, last.

Dates are not promised.

## Credits

shprd stands on other people's work. Thank you to:

| Project | By | License | What shprd owes it |
|---|---|---|---|
| [herdr](https://github.com/herdrdev/herdr) | herdrdev | Apache-2.0 | the terminal workspace shprd runs in on herdr |
| [tuios](https://github.com/Gaurav-Gosain/tuios) | Gaurav Gosain | MIT | the terminal workspace shprd runs in on tuios |
| [herdr-dagr](https://github.com/aemrebarut/herdr-dagr) | the herdr-dagr contributors | Apache-2.0 OR MIT | the live task graph (`dagr view`) and its run-file contract |
| [herdr-mobile-relay](https://github.com/0cv/herdr-mobile-relay) | Christophe Vidal | AGPL-3.0-or-later | phone and browser access on herdr |
| [herdr-cadence](https://github.com/zhenyufu/herdr-cadence) | David Fu | MIT | the scope-locked worktree and verified cherry-pick model shprd's engine follows |
| [herdr-projects](https://github.com/eliasstravik/herdr-projects) | Elias Stravik | MIT | the per-CLI launch, model and provider-error knowledge, and the review-gate rules |
| [skills](https://github.com/vercel-labs/skills) | Vercel | MIT | `npx skills`, the global skills shprd routes to agents |

Agent skills belong to their authors. shprd reads the ones you installed and
never ships them.

## License

[MIT](LICENSE).

How shprd stays clear of the licenses above:

- **It calls, it doesn't bundle.** herdr, tuios, dagr and herdr-mobile-relay are
  run as separate programs through their command lines and sockets. shprd does
  not link, vendor or redistribute any of them, so their terms don't extend
  to shprd. This matters most for herdr-mobile-relay (AGPL): shprd installs it
  from upstream on request and never ships or patches it.
- **Borrowed code keeps its notice.** Where shprd adapts code from an MIT or
  Apache-2.0 project, the file says where it came from, and the original
  copyright and license are listed in `THIRD_PARTY_NOTICES.md`. Code is only
  borrowed from MIT, or from Apache-2.0 OR MIT projects under their MIT option,
  so everything shprd ships stays MIT.

## Docs

- [Commands](docs/commands.md): the commands you run
- [Remote access](docs/remote.md): the web app, tunnels and the login password
- [Architecture](docs/architecture.md): engine, event log, host adapters, views
- [Run lifecycle](docs/workflow.md): from the first task to a landed pull request
- [The service](docs/service.md): the local service and its HTTP API

## Contributing

Developing shprd itself is covered in [AGENTS.md](AGENTS.md) (the gates and the
rules for every contributor) and the design wiki in [`docs/`](docs/README.md).
