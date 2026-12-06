# Commands

The commands you run yourself. On the Herdr desktop you rarely need them: the
layout starts the service and the chat does the planning. Every command supports
`--json`. Run `shprd <command> --help` for every flag. How the service and its
HTTP API work is in [The service](service.md).

## Set up

| Command | Does |
|---|---|
| `shprd doctor` | check CLIs, sign-ins, host, git and gh, and say what to fix |
| `shprd roster` | the agent CLIs installed here, with version, models and sign-in state |
| `shprd install herdr-desktop [--dry-run] [--uninstall]` | put shprd's layout, its `shprd-*` mods and their keys into the Herdr desktop's folder (`~/.config/herdr-app`, or `$HERDR_APP_HOME`). It owns only the files it wrote (a manifest holds a SHA-256 of each), stops and writes nothing on a clash with a file it did not write, never overwrites a key you bound, and puts back a layout Herdr pruned. `--uninstall` takes back exactly what it wrote |
| `shprd setup [--dry-run]` | herdr TUI: link the shprd plugin into herdr and bind its keys between `# >>> shprd` and `# <<< shprd` markers in herdr's `config.toml` |
| `shprd settings show\|get\|set\|unset` | the settings: roles (`roles.worker.agent`, `roles.reviewer.model`, …) and workflow keys (`tasks.merge`, `tasks.max_running`, …), each printed with the layer it came from. `set` refuses a reviewer of the worker's model family |
| `shprd set orchestrator\|reviewer <agent> [--effort E]`, `shprd set workers <agent>…` | change the roster in your global config, or a repository's with `--repo <path>`; e.g. `shprd set reviewer codex/gpt-6-luna --effort high` |
| `shprd prompts list\|show\|path\|reset <id>` | the prompts each role starts with, stored under `~/.config/shprd/prompts/`; your edits are kept, `reset` brings back the shipped words |

## Day to day

| Command | Does |
|---|---|
| `shprd` / `shprd status` | tasks, agents, quota, and what needs you |
| `shprd brief` | a short, paste-able summary any agent can resume from |
| `shprd land` | push the integration branch and open or update its pull request; `shprd land --merge` merges it, only with green checks, the reviewed head and your approval |
| `shprd approve` | approve the open pull request, for a solo maintainer who can't approve their own on GitHub; humans only, needs a terminal |
| `shprd drop <task> --reason TEXT` | drop a task you decided not to do, so it stops blocking the run. It asks you at a terminal; a 'no' or a missing terminal writes nothing. The branch is kept and the pull request lists the task and your reason |
| `shprd override --task <ID> --rule <RULE> --reason <TEXT>` | set a rule aside for one task (today `integrate_after_failed_gate`). Humans only, needs a terminal, and the pull request is marked `degraded-review` |
| `shprd readmit <agent>` | let the run use an agent again after it ran dry |
| `shprd janitor [--apply]` | show, or apply, the cleanup of what shprd created: worktrees, branches, the merged remote branch |
| `shprd restore <task>` | bring back archived work |
| `shprd run start` / `shprd run finish` | start or finish a run by hand (the desktop does this for you) |

## Phone and browser

| Command | Does |
|---|---|
| `shprd web password set` / `clear` | set or forget the login password every tunnel's browser must enter. `set` asks twice at this terminal with no echo; at least 12 characters, not a very common password, not this machine's name. Both end every session. Local only: no web route can set it |
| `shprd web up [--tunnel P] [--stable] [--show-url]` | put the web app on a tunnel. `P` is `tailscale`, `cloudflared`, `cloudflared-named`, `ngrok` or `tunnl`; without it the `web.tunnel` setting decides (`tailscale` by default). Every provider but `tailscale` refuses to start until a password is set. The providers are your own programs from `PATH`; nothing is downloaded. The link is masked unless `--show-url` (the link is the address of a login page: do not paste it in a chat) |
| `shprd web down` | stop the tunnel |
| `shprd web status [--show-url]` | whether a tunnel is up, the provider and the masked link |
| `shprd web sessions [--revoke ID \| --revoke-all]` | list the signed-in browsers, or end one or all |

The remote settings are `web.tunnel`, `web.stable`, `web.cloudflared_name` and
`web.cloudflared_host`. A repository's committed settings file cannot set any
`web.*` key: where a shell is exposed is your decision, not a cloned repo's. See
[Remote access](remote.md).

## Agent names

Agent and model strings use the CLI's own model names: `program/model`, e.g.
`opencode/deepseek-v4.1-flash-free` or `claude/claude-opus-5-5`, with effort set
separately (`--effort high`). Pi's models must name their provider, because the
same model id can be served by several providers:
`pi/Command Code/deepseek/deepseek-v4.1-flash`.

## Repository config

A repository can keep its checks and review rules in `.shprd/config.toml`:

```toml
[gates]
integration = ["cargo fmt --all --check", "cargo test --workspace"]

[review]
must_fix = "major"   # findings this severe or worse fail the review
rounds = 2           # failed reviews before shprd escalates to you

[land]
merge = "ask"        # your own global file only; a repository's file is ignored for it
protected = ["main", "master"]
```

`merge = "ask"` merges only after your approval; `"checks"` also merges once the
checks pass; `"auto"` also without waiting, never into a protected branch.
Reviewers never run with auto-approve.

## What agents call

Workers and the coordinator talk to shprd through `shprd agent …`, `shprd task
status` and `shprd ask …`. The engine checks every one and refuses illegal
moves. You do not type these; the full list is in `shprd agent --help`.
