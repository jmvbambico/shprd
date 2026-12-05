# Decisions

Oldest first; new entries go at the end. Each entry: what was decided, and why. Pages hold the current
truth; this log holds how we got there.

## 2026-10-27

- **Release on every merge after v0.1.0.** Each approved PR merged into `main`
  gets the next semver tag, computed from Conventional Commits, and a published
  GitHub Release with binaries. Tag-only (no bump commit), so protected `main`
  needs no bypass. See [plan.md](plan.md#releases-after-v010).
- **Build plan proposed** ([plan.md](plan.md)): M0–M9 with gates. The dogfood
  point is after M6, when shprd builds shprd.
- **Keys confirmed free:** `prefix+alt+<letter>` has no default binding on
  either herdr or tuios.
- **tuios speaks herdr** (plugins, socket, CLI shim). M8 starts by trying the
  herdr adapter and herdr-mobile-relay on it before writing tuios-native code.
- **Language: Rust.** The projects we're most likely to borrow from (herdr-cadence,
  herdr-projects, herdr-dagr) are Rust.
- **License: MIT.** It's compatible with everything shprd might borrow, and it
  isn't misleading about code that keeps upstream MIT conditions. Replaced an
  initial WTFPL.
- **Docs live in `docs/` as a wiki**, starting at [docs/README.md](README.md).
- **Tabs:** tab 1 is `shprd·chat`, which isn't an agent; tab 2 is the real
  orchestrator CLI, visible. Tab names are role symbol + `cli·task`, never
  `T<n>`. See [Roles and tabs](roles.md).
- **Keys:** `prefix+alt+<letter>` on both herdr and tuios. Plain prefix letters
  collide differently on each. See [Multiplexers](multiplexers.md).
- **Skills:** global skills (`~/.agents/skills`, via `npx skills`) are routed
  and curated; CLI-native skills are honoured as-is. Curating npx skills for
  compatibility is a maintainer commitment. See [Skills](skills.md).
- **First-release CLIs:** claude, codex, opencode, kilo, pi.
- **Chat pane direction: Transcript.** Calm single column; engine facts appear
  as cards rendered from events.
- **The orchestrator runs as a real CLI**, and `shprd·chat` reads its
  conversation record. A headless orchestrator would give a cleaner stream, but
  the phone relay couldn't see it.
- **Own engine, two hosts.** herdr-projects and herdr-cadence are tied to herdr,
  so supporting tuios requires shprd's own engine with a thin adapter per
  multiplexer.
- **The engine owns state.** An append-only event log; every view (dagr, brief,
  PR body) is rendered from it by code. No LLM writes status files.
- **Integration and landing are engine steps, not LLM roles.** Pushing, opening
  a PR and pruning are deterministic. Conflict repair goes back to a worker.
- **Remote stays host-specific.** herdr-mobile-relay on herdr; tuios's own web
  and SSH access on tuios. Porting the relay would mean maintaining an AGPL fork.
- **Leaving og.** shprd replaces og (Omnigent) with a pure-TUI harness. It keeps
  og's workflow without og's setup burden.

## 2026-10-28

- **Autonomy is chosen at setup.** A Security step offers four styles (hands-on,
  supervised, autonomous to PR, fully autonomous). The default recommendation is
  autonomous to PR. With an auto-approving orchestrator the PR gate is a brief
  rule, not enforcement, and setup says so. Reviewers never auto-approve.

## 2026-10-29

- **M6 gate passed (dogfood).** shprd built its own fixes end to end on real
  herdr: runs r2fee5d (#12), rb3b71f (#13) and r7ed65f (#19). In r7ed65f every
  review verdict was recorded by the engine with reviewer provenance, the
  watchdog woke the orchestrator (22 notices), and no human touched the
  ledger. Recovery gaps the runs exposed were fixed in #14–#18 and #20.
- **Destructive or trust-bearing verbs are a human's, at a terminal.**
  `approve`, `override`, `drop` and `down --abandon` refuse non-human actors in
  the core rules and ask y/N on a real terminal, which an agent's shell never
  has. `SHPRD_ACTOR` alone is a label, not a credential.
- **Review verdicts carry provenance.** Only the engine records a review gate,
  from the reviewer's own findings file, naming the review request it answers;
  `cross-vendor-review: passed` requires that record.
- **Review rounds stay at two before asking the human**, as configured; going
  past them is the human's call, recorded in the PR body.

## 2026-11-14

- **Pivot: re-implement Shepherdr's design in Rust.** Shepherdr (MIT) is the
  reference for workflow and agent settings; shprd adds more agent CLIs, custom
  roles with system prompts, a dagr-like graph, more tunnels with a password
  login, and its engine guarantees. Forking Shepherdr's JS was rejected for
  performance and stack reasons.
- **Herdr desktop first, then herdr TUI and tuios.** Desktop: a layout plus thin
  JS mods over `shprd serve`. herdr TUI: a plugin; tuios installs the same
  plugin. The terminal hosts may lose some UX but stay as close to desktop as
  they can. rex is planned later.
- **No setup wizard**; agent setup is a settings page. The tab-per-agent
  launcher (`shprd up`) is retired in favour of a space per task.
  *Superseded by 2026-11-18: there is no space or tab per task.*
- **The web app is TypeScript**; everything else stays in this repo in Rust.- **One PR per task, as in Shepherdr.** Each task's branch gets its own PR,
  merged by policy (`ask`, `checks`, `auto`). The run-level integration branch
  is retired from the product workflow.
- **Review stays cross-vendor and engine-recorded.** The worker must hand in
  work it has tested in good faith (it runs the repo's checks and says which);
  the engine then sends the diff to a reviewer from a different vendor and
  records the findings. A worker's own self-review is not a review.
- **Remote: one user in v1.** Tailscale is used automatically when present;
  a public tunnel (Cloudflare, ngrok, tunnl.gg) can't be turned on until a
  password is set.
- **Out of v1:** voice and dictation, the agent-driven browser view, and
  multi-machine "serve from". Automations and artifacts come after M10.
  (Amended 2026-11-29: v0.1.0 stays single-machine, but two spikes after M12
  decide whether to build cross-machine work; see the 2026-11-29 entry.)
- **Smaller calls:** agents report status through `shprd` commands that append
  to the ledger under its lock; a Shepherdr "space" maps to a repo; permission
  modes use Shepherdr's set; the look follows Herdr's default theme.

## 2026-11-18

The person's decisions after the M11 desktop audit. They replace 2026-11-14's
"a space per task".

- **Agents follow Shepherdr v3.1.34.** No tab or space per task or agent. Workers
  and reviewers run as labelled `hc` children with a real terminal. There is one
  space per repo, and its coordinator lives there. You reach an agent through its
  task's thread, which switches between Chat and Terminal; the terminal is live
  and you can type into it. A read-only stream of the screen is only the
  fallback, for a client that cannot bind a terminal.
- **Tasks and the graph are one panel**, with a Tasks | Graph switch. The graph
  is drawn natively from the board's data, not by a dagr terminal.
- **The Spaces sidebar is a tree:** space, then its live tasks, then the working
  agent. It shows only live tasks: one with an agent on it, one that needs you,
  one that is ready, or one that has gone wrong. The Tasks panel is the overall
  view. "+" makes a new space, and there is no footer. An Agents pane below lists
  the live agents; a finished one stays for 30 minutes. Picking a space filters
  Tasks and the Graph.
- **The coordinator is the space's Assistant chat tab**, not a terminal tab.

Not yet true in the code: `layouts/shprd.json` on `integration/m11` still has a
`sidebar-footer` block (the `shprd-chrome` mod's three rows). Removing it is the
decision; it has not landed.

## 2026-11-22

M11 is finished on `integration/m11`, and the way work is done changes with it.

- **shprd coordinates its own development.** From now on a shprd coordinator,
  inside the shprd layout, plans the tasks. Workers are claude on sonnet and the
  reviewer is pi on GLM. This replaces the Shepherdr coordinator.
- **When shprd misbehaves while coordinating, that is planned as a task.** It is
  not worked around.

## 2026-11-28

- **M12 is herdr TUI only.** tuios moves to a later milestone, by the person's
  decision; the terminal host work is not split across two multiplexers at once.
  See [plan.md](plan.md#m12--herdr-tui).
- **The API types get their own crate.** `shprd-api` holds the DTOs, actions and
  ts-rs bindings, so `shprd-tui` and the web app read one shape instead of
  reaching into the service.

## 2026-11-29

- **Explore cross-machine orchestration after M12.** v0.1.0 stays
  single-machine, so "multi-machine is out of v1" (2026-11-14) still holds for
  the release. Two report-only spikes after M12 decide whether to build it:
  Herdr desktop's Add machine with shprd on a second Mac, and the "two boards"
  design. The leading shape is two boards over ssh with origin as the code
  path, and only machine A lands. See
  [plan.md](plan.md#after-m14-cross-machine-spikes).
- **Multiplexer order is herdr TUI (M12), then rex, then tuios last.**

## 2026-12-01

- **M13 is the audit hardening milestone; v0.1.0 and every later milestone
  move up by one.** M13 fixes everything in the full code audit of 2026-12-01
  (fix plan P1-P13 and L1-L8, tasks SHP-71 to SHP-91). The release is now M14;
  rex, tuios and the two cross-machine spikes follow it. See
  [plan.md](plan.md#m13--audit-hardening).

## 2026-12-02

- **M13 is done; M13.5 is the re-audit hardening milestone, between M13 and
  M14.** M13.5 fixes everything in the re-audit of 2026-12-02 (plan rows
  T1-T20, tasks SHP-133 to SHP-152) on `integration/m13.5`. No milestone is
  renumbered: v0.1.0 stays M14. See
  [plan.md](plan.md#m135--re-audit-hardening).

## 2026-12-03

- **Accept guards against accidents, not a hostile agent (audit NS2, S34).**
  The person chose this threat model: ask 1796249273168.92737.0 (SHP-144, raised again
  in attempt 1 after the first ask expired; event seq 426) was answered by the
  person "(a) Accidents only" (seq 427, actor human). The first ask,
  1796229249988.46327.0, expired unanswered. The user key stays a `0600` file in
  `~/.config/shprd`; it keeps an agent that only holds the bearer token, or that
  acts by mistake, from landing a task. It is not a control against an agent
  running as the same user that reads the key or the other state files. Not
  chosen, and still open if the threat changes: the key in the macOS keychain
  behind user presence (Touch ID or password), or agents under a separate uid
  or a sandbox profile that denies `~/.config/shprd`. See
  [remote.md](remote.md#what-accept-guards-against).

## 2026-12-04

- **The merge mode is inside the Accept guard, by every route (audit MS2).**
  The person decided, after audit round 2, that `tasks.merge` (ask, checks,
  auto) and its alias `land.merge` need the person like Accept does. The check
  on `PUT /api/settings` now reads the parsed key, so an alias, padding or case
  no longer goes round it, and `shprd settings set` / `unset` of the merge mode
  or a role's permission mode refuses an agent actor and needs the user key.
  Same threat model as 2026-12-03: it stops the token or a prompt, not an agent
  that reads the key file or writes the settings file itself. See
  [remote.md](remote.md#what-accept-guards-against).

- **v0.1.0 ships as the Herdr desktop plugin first.** The person decided that
  the first release is the Herdr desktop plugin only: release binaries for
  macOS arm64 and x86_64 with the web app embedded, a Homebrew tap,
  `shprd install herdr-desktop`, install docs for the desktop, a clean-machine
  run on the desktop and the `THIRD_PARTY_NOTICES.md` audit. The herdr TUI
  release (with Linux binaries), the cross-machine spikes, Rex and tuios (last)
  follow it, in that order. M14 keeps its number. See
  [plan.md](plan.md#m14--v010).

## 2026-12-05

- **Updates reach people through the shprd install, not the gallery.** The
  person asked for updates to reach people who already installed the layout.
  Herdr never updates gallery copies of a layout, so the supported path is the
  shprd install: `brew upgrade shprd` updates the binary, and the desktop
  layout is brought up to the running version afterwards, keeping the person's
  edits. Settings gets an Updates page (Auto-update off by default). See
  [plan.md](plan.md#m14--v010).
