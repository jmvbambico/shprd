# The service

The service behind the desktop layout, the web app and the CLI. This page is the reference for integrators and contributors; if you only use shprd, [Commands](commands.md) is what you want.

On the Herdr desktop nobody types `shprd serve`: the window starts the one service and
registers each space the person adds. A folder that is not a git repository is served too; at the person's
first chat message the service makes it one (`git init` on `main`, a `.shprd/config.toml`
with the test commands it found, an ignore for the run's files, and a first commit of what
was there) and says so in one plain line in the chat. A folder inside a repository serves
that repository. Showing a folder never makes a repository. The first task starts the run
(base: the checked-out branch, integration branch `integration/r<time>`), so no
`shprd run start` is needed either.

`shprd serve` binds 127.0.0.1 only. There is **one service per user**, for every
repository: one state directory (`$XDG_STATE_HOME/shprd`), one port, one token and
one `service.json` (port, id, pid, version). A client finds it there and reads the
port from the record rather than guessing. On a clean stop it removes `service.json`.
The same folder holds the service's remote files: `web-auth.json` (the password's
argon2id hash), `sessions.json` (the SHA-256 of each session id, never the id) and
`web.json` (the tunnel's record), so `shprd web` works from any folder. All are
private to you (mode 0600). A state directory allows one service at a time.

Each repository the service serves has its own run, event log (`.shprd/` in the
repository), tick, news and coordinator, and a directory of its own,
`<state>/repos/<name>-<hash>/` (`<name>` is the folder's name, `<hash>` an FNV-1a hash of
its full path), holding its `changes` file and last pass. That name is the repository's
stable id in the API. A repository is **registered** with the running service:
`POST /api/repos {folder}` (idempotent, answers `{id, root, dir}` at once and prepares
the repository's space and coordinator in the background), `PUT /api/repos {folders}`
(exactly the layout's spaces: new ones are registered, every other repository stops
being ticked and is dropped, and its coordinator is left idle where it is),
`DELETE /api/repos {folder}`, and `GET /api/repos`. The three writes take the token
door only, never a web session. `shprd serve --repo <path>` (or started inside a
repository) registers that repository before it answers, and never drops it.

Every repository-scoped route (`state`, `changes`, `asks`, `chat`, `terminal`, `action`,
`graph`, `tasks`, `settings`, `coordinator`, `agents`, `ws`) names its repository with
`?repo=<id or path>` (or the `x-shprd-repo` header). Only a registered repository
resolves, and the value is never opened as a path. A request that names none is
answered by the only repository registered, and refused in words when there are none
or several. Health, login, sessions, tunnels, `roster` and `prompts` are the
service's own and name no repository.

Starting the one service: the first `shprd serve` after an upgrade stops the
per-repository services an earlier version ran (only a pid its own record names, and
only while that pid is still a `shprd serve`), removes their records, and keeps one
web password (the newest) as the service's own; the others are dropped and
`shprd web password set` asks again.

The Herdr desktop starts the service itself, once, when its layout loads (a core
terminal named `shprd-service`, kept across space switches and window restarts), and
tells it every space's folder. Switching spaces only changes which repository the
panels read: nothing is started or looked for again. The footer says
`shprd: service up · <repository>`, or the reason in plain words when a start fails.
Nobody types `shprd serve`.

The web app (`web/dist`, embedded in the binary) is served from the same
listener: any path that is not `/api…` is an asset, or `index.html` for an
extensionless path. A binary built without `web/dist` still serves the API and
says how to build the app.

| Route | Does |
|---|---|
| `GET /api/health` | `{ok, id, version}`; needs no credential |
| `POST /api/login` | `{password, remember?}`; starts a session and sets its cookie (`remember`: 30 days idle instead of 12 hours); with a session already, it enters the password again to make it fresh (`refreshed: true`). One failure message for a wrong, an absent or an expired credential; needs no credential, but is rate limited |
| `POST /api/logout` | end this session |
| `GET /api/session` | who is asking: `via` (token or session), whether the password is still fresh, whether a password is set at all, and the session's id, times and label |
| `GET /api/sessions`, `DELETE /api/sessions/{id}` | the live sessions and which one asked / end one (by the 12-character id) |
| `GET /api/tunnels`, `POST /api/tunnels/start`, `POST /api/tunnels/stop` | the tunnel as `shprd web status` shows it (provider, link, QR as SVG, whether a password is set, every provider, and `tailnet_user` on a request that came through Tailscale serve) / start one (`{provider?, stable?}`; a session needs a fresh password) / stop it |
| `GET /api/state` | the snapshot: tasks with their derived status (`Needs you`, `Working`, …), `needs`, `asks`, agents, `run` (null with a `hint`, "no tasks yet: say what you want in the chat", when there is no run yet), `last_tick` (the last pass's steps and failures), `spaces` (one per repo: id, name, folder, branch, and Herdr's own `herdr_id` and `herdr_name` when the host has them) and `live_agents` (each worker, reviewer or coordinator the host lists: id, space, task, role, program, state `working`, `needs_you`, `idle` or `done`, its terminal id, and start, end and since times) |
| `GET /api/changes`, `GET /api/ws` | what changed since a seq / the same pushed over a socket. A browser cannot set headers on a socket handshake, so `/api/ws` alone also takes the bearer token as `?token=` |
| `GET /api/asks`, `POST /api/asks/answer` | open needs-you cards / answer one (`{task, ask, answer}`) |
| `POST /api/action` | the person's actions on a task (`task.add`, `status`, `start`, `retry`, `stop`, `drop`, `drop_many`, `accept`, `resend_brief`). `task.drop_many` (`{tasks, reason}`) drops several tasks with one reason, skipping the ones the rules refuse and naming them in `skipped`. `task.drop` and `task.drop_many` are destructive: through a session it needs a password entered in the last five minutes, else `401` with `code: reauth` |
| `GET\|PUT /api/settings` | the settings verbs over HTTP |
| `GET /api/prompts`, `GET\|PUT\|DELETE /api/prompts/{id}` | the prompts: list, read, write, reset to the shipped words |
| `POST /api/tasks` | add a task, as `shprd agent task add` does |
| `GET /api/tasks/{id}/changes` | the task's branch against the branch it was cut from (the integration branch), for the accept card |
| `GET /api/chat?space=&since=`, `POST /api/chat` | what a space's agent wrote since a point, read from the program's own transcript (Claude Code, Codex, Pi, OpenCode) / type one turn into it, as the person (`{space, text}`; the answer's `notice` is one plain sentence about what shprd did first, such as making the folder a repository). `space` is `coordinator` or a task id; absent means the coordinator |
| `GET /api/terminal?space=&pane=` | upgrade to a WebSocket on one agent's terminal. `space` is `coordinator`, a task id or `agent:<id>` (a listed agent); a `pane` must equal the one the service resolves. It watches by default (the screen is pushed whole when it changes; the pane is never resized) and types only after the client sends `input_open`. Messages: server `hello`, `screen`, `input_ready`, `notice`, `ended`, `pong`; client `input_open`, `input`, `key`, `ping`. At most 8 sockets open, 200 client messages per 10 s per socket, 16 KiB per input; nothing typed is logged |
| `GET /api/agents/{id}/output?lines=N`, `POST /api/agents/{id}/attach` | a listed agent's recent screen, read-only (the fallback for a client that cannot bind a terminal; a finished agent's stays readable) / what to bind a real terminal to (its terminal id and its socket path) |
| `POST /api/agents` | start a program in a new tab, in the run's space (the "+" menu's *Start an agent*) |
| `GET /api/graph`, `GET /api/graph/run` | where dagr is (`$SHPRD_DAGR_BIN`, the `graph.dagr` setting, `PATH`, then the herdr-dagr plugin folder), which probe found it, and the command that draws the run / the run document (`.dagr/run.json`) verbatim, which the web app draws itself; `404` before the first one is written |
| `GET /api/roster` | the programs a role may run, with their models and effort levels |

Every route but health and login passes the gate, in this order:

1. **`Host`** must be a name the service answers to: `127.0.0.1`, `localhost`,
   `[::1]`, or the host of the tunnel that is up (added on start, removed on
   stop). Anything else is `421`, on every route, health and login included.
2. **A credential** by either door: the bearer token (the mods and the CLI, from
   loopback) or a session cookie (a browser that entered the password). Missing
   or no longer valid is `401`.
3. **A write or a socket upgrade** also needs an `Origin` equal to the page's own
   origin (the token door's, when it sends one, must be loopback), and `x-shprd: 1`
   (not on a socket upgrade, where the browser sets the handshake and `Origin`
   is the rule). Refused with `403`.
4. **Rate limits**, keyed on the peer address (`X-Forwarded-For` is ignored):
   `429` with `Retry-After`. See [Remote access](remote.md#rate-limits).

The tick (every `tasks.tick_secs`, at most `tasks.max_running`
tasks at once) starts queued tasks whose deps landed, starts the reviewer role on a
hand-in, records the verdict, sends a failed task back while review rounds are
left and escalates to a needs-you card when they are not, lands what
`tasks.merge` allows (asked about the branch the landing writes, not the base),
and closes the landed task's agents. A failed step is logged on stderr at the level
`SHPRD_LOG` sets (`warn` by default) and kept in `last_tick`.

At startup `serve` creates or reuses the repo's one space, labelled exactly
`shprd · <repo folder name>`, and starts the coordinator agent in it (or finds it
running after a restart). A task gets no space and no tab: its worker and reviewer
run as agents the host lists, headless, and show in `live_agents`. When the
checkout is under the temporary directory and the socket is not, `serve` makes no
space (a live check must never reach your own Herdr) and says so in its banner;
the API still serves. The graph is no longer a terminal the service starts.

`serve` picks its host from the `host` setting: `auto` (the default: the Herdr desktop
when its `herdr-core` answers, else herdr; never tuios), `herdr-desktop`, `herdr` or
`tuios`. A change to `tasks.tick_secs` or `tasks.max_running` takes effect on the next
pass, without a restart. A `serve` whose lock was left by a crashed one starts anyway;
a live one is refused. The mods follow a restarted service, on the same port or a new
one.

The remote settings are `web.tunnel` (the provider `shprd web up` uses without
`--tunnel`), `web.stable`, `web.cloudflared_name` and `web.cloudflared_host` (the
last two name a `cloudflared-named` tunnel and its hostname). A repository's
committed settings file cannot set any `web.*` key: where a shell is exposed is
your decision, not a cloned repo's.
