// The one place the web app talks to `shprd serve`.
//
// Every request goes through here so three things cannot be forgotten:
//
// - `credentials: "same-origin"`, which is what sends the session cookie; the
//   service never accepts a page without it (M11.1's gate);
// - `x-shprd: 1` on every write, the same header the Herdr mods send, so a
//   cross-site form cannot post one;
// - a `401` puts the app back on the login screen, and a `{code: "reauth"}`
//   answer asks for the password again rather than pretending the session is
//   still fresh.
//
// The request and answer shapes come from `web/src/gen/`, which is generated
// from the service's DTOs (`cargo run -p shprd-server --example export-ts`).
// Nothing here hand-writes a shape the service already owns.

import type {
  Action,
  ActionReply,
  AnswerAsk,
  AskListDto,
  AskReply,
  ChangeDto,
  ChatDto,
  ChatSendDto,
  ChatSendReply,
  ChatAnswerDto,
  ChatAnswerReply,
  ClientMessage,
  LiveAgentsDto,
  LoginReply,
  LoginRequest,
  GraphDto,
  NewTaskDto,
  PromptDto,
  PromptListDto,
  PromptPutDto,
  ReposDto,
  LogoutReply,
  RosterDto,
  SessionDto,
  SessionListDto,
  SettingsDto,
  SettingsPutDto,
  SettingsWriteDto,
  SnapshotDto,
  TaskChangesDto,
  TerminalClientMsg,
  TerminalServerMsg,
  TunnelStartRequest,
  TunnelStatusDto,
  UpdatesDto,
  WsMessage,
} from "../gen";

/** The header every write carries; the service refuses one without it. */
export const WRITE_HEADER = "x-shprd";

/**
 * A refusal, typed.
 *
 * `status` is the HTTP status, `code` the service's own word (or `network` when
 * the request never arrived), and `retryAfter` the seconds a `429` asks for.
 */
export class ApiError extends Error {
  /** The HTTP status, or `0` when the request never reached the service. */
  readonly status: number;
  /** The service's code, or `network` / `unsupported` for local failures. */
  readonly code: string;
  /** The `Retry-After` a rate limit named, in seconds. */
  readonly retryAfter?: number;

  /** Builds one refusal. */
  constructor(status: number, code: string, message: string, retryAfter?: number) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.code = code;
    if (retryAfter !== undefined) {
      this.retryAfter = retryAfter;
    }
  }

  /** Whether this refusal is the login screen's business. */
  get signsOut(): boolean {
    return this.status === 401 && this.code !== "rate_limited";
  }
}

/** What a caller may hand the client; everything has a production default. */
export interface ClientOptions {
  /** Origin prefix, `""` for the page's own origin. */
  base?: string;
  /** `fetch`, injectable so a test never touches the network. */
  fetch?: FetchLike;
  /** `WebSocket`, injectable for the same reason. */
  WebSocket?: WebSocketLikeCtor;
}

/** The slice of `fetch` the client uses. */
export type FetchLike = (
  input: string,
  init?: RequestInit,
) => Promise<Response>;

/** One socket message handler set; unknown message types are ignored. */
export interface SocketHandlers {
  /** The service introduced itself. */
  hello?: (hello: Extract<WsMessage, { type: "hello" }>) => void;
  /** Something in the run changed. */
  change?: (change: ChangeDto) => void;
  /** The socket opened. */
  open?: () => void;
  /** The socket closed, for whatever reason. */
  close?: () => void;
}

/** The client's view of one socket. */
export interface Socket {
  /** Sends one message, when the socket is open. */
  send(message: ClientMessage): void;
  /** Closes the socket; safe to call twice. */
  close(): void;
}

/** The subset of `WebSocket` the client drives. */
export interface WebSocketLike {
  /** Called when the socket opens. */
  onopen: (() => void) | null;
  /** Called for every frame the service sends. */
  onmessage: ((event: { data: unknown }) => void) | null;
  /** Called when the socket closes, with the close code when the browser gives one. */
  onclose: ((event?: { code?: number }) => void) | null;
  /** Called when the socket cannot connect. */
  onerror: (() => void) | null;
  /** Sends one frame. */
  send(data: string): void;
  /** Closes the socket. */
  close(): void;
}

/** The constructor shape a `WebSocketLike` factory has. */
export type WebSocketLikeCtor = new (url: string) => WebSocketLike;

/** What `GET /api/changes` answers with when nothing changed, as `null`. */
const NO_CHANGE = 204;

/** A conditional read's "what you hold is current". */
const NOT_MODIFIED = 304;

/** How long a change long-poll waits when the caller says nothing. */
export const DEFAULT_CHANGE_WAIT_MS = 10_000;

/** The routes one repository answers: they carry `?repo=` when the page names one. */
const REPO_ROUTES = /^\/api\/(state|changes|asks|chat|terminal|action|graph|tasks|settings|coordinator|agents|ws)(\/|\?|$)/;

/**
 * `path` with the repository the page names (`?repo=<id or folder>` on the page's
 * own address). One `shprd serve` serves every repository; a page that names none
 * is answered by the only repository registered, and refused in words when there
 * are several.
 */
function scopedPath(path: string, fallback: string | null = null, forced = false): string {
  if (!REPO_ROUTES.test(path)) return path;
  let repo: string | null = null;
  if (!forced) {
    try {
      repo = new URLSearchParams(globalThis.location?.search ?? "").get("repo");
    } catch {
      repo = null;
    }
  }
  repo = repo ?? fallback;
  if (!repo) return path;
  return `${path}${path.includes("?") ? "&" : "?"}repo=${encodeURIComponent(repo)}`;
}

/** Whether a 400 is the service's "several repositories: name one" refusal. */
async function isRepoRefusal(response: Response): Promise<boolean> {
  try {
    const body = (await response.clone().json()) as { message?: string };
    return typeof body.message === "string" && body.message.includes("name one with ?repo");
  } catch {
    return false;
  }
}

/** Puts the repository the client fell back to in the page address, so it shows and sticks. */
function pinRepoInAddress(repo: string, replace = false): void {
  try {
    const url = new URL(globalThis.location.href);
    if (replace || !url.searchParams.has("repo")) {
      url.searchParams.set("repo", repo);
      globalThis.history.replaceState(null, "", url);
    }
  } catch {
    // No address to write to (a test, a worker): the kept id still holds.
  }
}

/**
 * One client for one service.
 *
 * Build it once per page and pass it down; a component that constructs one per
 * render would open a socket per render.
 */
export class ApiClient {
  readonly #base: string;
  readonly #fetch: FetchLike;
  readonly #WebSocket: WebSocketLikeCtor | undefined;
  #repo: string | null | undefined;
  /** The repository the page last showed (from its address), tried before the first listed. */
  #shown: string | null = null;
  /** True once {@link ApiClient.useRepo} named a repository: it then beats the page address. */
  #forced = false;
  /** The change sockets {@link ApiClient.connect} opened, reopened by {@link ApiClient.useRepo}. */
  readonly #sockets = new Set<{ reopen: () => void }>();
  readonly #unauthorized = new Set<() => void>();
  readonly #reauth = new Set<() => void>();
  readonly #loggedIn = new Set<() => void>();
  readonly #reauthDismissed = new Set<() => void>();

  /** Builds a client; the defaults are the browser's own `fetch`/`WebSocket`. */
  constructor(options: ClientOptions = {}) {
    this.#base = (options.base ?? "").replace(/\/$/, "");
    this.#fetch = options.fetch ?? ((input, init) => globalThis.fetch(input, init));
    this.#WebSocket =
      options.WebSocket ??
      (globalThis.WebSocket as unknown as WebSocketLikeCtor | undefined);
  }

  /**
   * Calls `listener` when a request was refused with `401`.
   *
   * The app mounts the login screen on it. Returns the unsubscribe function, so
   * a React effect can clean up.
   */
  onUnauthorized(listener: () => void): () => void {
    this.#unauthorized.add(listener);
    return () => {
      this.#unauthorized.delete(listener);
    };
  }

  /**
   * Calls `listener` when the service answered `{code: "reauth"}`.
   *
   * That is a destructive verb that wants the password entered again; the app
   * shows its re-authenticate dialog on it.
   */
  onReauth(listener: () => void): () => void {
    this.#reauth.add(listener);
    return () => {
      this.#reauth.delete(listener);
    };
  }

  /** Calls `listener` after a password was accepted (a fresh session), so a refused answer can go again. */
  onLoggedIn(listener: () => void): () => void {
    this.#loggedIn.add(listener);
    return () => {
      this.#loggedIn.delete(listener);
    };
  }

  /** Calls `listener` when the password prompt was dismissed without a password, so a refused action waiting on it is dropped. */
  onReauthDismissed(listener: () => void): () => void {
    this.#reauthDismissed.add(listener);
    return () => {
      this.#reauthDismissed.delete(listener);
    };
  }

  /** Tells every listener of {@link onReauthDismissed} that the password prompt was dismissed. */
  dismissReauth(): void {
    this.#emit(this.#reauthDismissed);
  }

  // --- the login door -----------------------------------------------------

  /**
   * `GET /api/session`: the live session, or `null` when there is none.
   *
   * A service older than the login routes answers `404`; that is a signed-out
   * app, not an error, so the login screen shows and the rest fails closed.
   */
  async session(): Promise<SessionDto | null> {
    try {
      return await this.#get<SessionDto>("/api/session");
    } catch (error) {
      if (error instanceof ApiError && (error.status === 401 || error.status === 404)) {
        return null;
      }
      throw error;
    }
  }

  /**
   * `POST /api/login`: trades the password for a session cookie.
   *
   * A wrong password is a `401` with `{code, message}` and a rate limit is a
   * `429` with `Retry-After`; neither signs the app out, because the app is
   * already signed out.
   */
  async login(password: string, remember: boolean): Promise<LoginReply> {
    const body: LoginRequest = { password, remember };
    const reply = await this.#request<LoginReply>("POST", "/api/login", {
      body,
      signOut: false,
    });
    this.#emit(this.#loggedIn);
    return reply;
  }

  /** `POST /api/logout`: deletes the session and shows the login screen. */
  async logout(): Promise<void> {
    await this.#request<void>("POST", "/api/logout", { signOut: false });
    this.#emit(this.#unauthorized);
  }

  // --- reads --------------------------------------------------------------

  /** `GET /api/state`: the whole board, folded now. */
  async state(): Promise<SnapshotDto> {
    const snapshot = await this.#get<SnapshotDto>("/api/state");
    // The repository this board is of: what the page shows, kept for a later fallback.
    this.#shown = snapshot?.run?.repo ?? this.#shown;
    return snapshot;
  }

  /**
   * `GET /api/state?since=<version>`: the board, or `null` when the board held
   * (`since`, a snapshot's `version`) is still the board (`304`, no body).
   */
  async stateSince(since: string | null | undefined): Promise<SnapshotDto | null> {
    if (!since) {
      return this.state();
    }
    const snapshot = await this.#get<SnapshotDto | undefined>(`/api/state?since=${encodeURIComponent(since)}`);
    if (snapshot === undefined) {
      return null;
    }
    this.#shown = snapshot?.run?.repo ?? this.#shown;
    return snapshot;
  }

  /**
   * `GET /api/changes?since=`: what changed after `since`.
   *
   * The service holds the request open for `waitMs` and answers `204` when
   * nothing happened, which is `null` here.
   */
  async changes(since: number, waitMs = DEFAULT_CHANGE_WAIT_MS): Promise<ChangeDto | null> {
    const seconds = Math.max(0, Math.ceil(waitMs / 1000));
    const response = await this.#send(
      "GET",
      `/api/changes?since=${since}&timeout=${seconds}`,
      undefined,
    );
    if (response.status === NO_CHANGE) {
      return null;
    }
    if (!response.ok) {
      throw await this.#failure(response);
    }
    return (await response.json()) as ChangeDto;
  }

  /** `GET /api/repos`: every repository the service serves, with its display name and branch. */
  repos(): Promise<ReposDto> {
    return this.#get<ReposDto>("/api/repos");
  }

  /**
   * `GET /api/live-agents`: every repository's agents and needs in one read.
   *
   * With `since` (the `version` of the answer held) it answers `null` while
   * nothing moved (`304`), so a phone can poll it cheaply.
   */
  async liveAgents(since?: string | null): Promise<LiveAgentsDto | null> {
    const path = since ? `/api/live-agents?since=${encodeURIComponent(since)}` : "/api/live-agents";
    const answer = await this.#get<LiveAgentsDto | undefined>(path);
    return answer ?? null;
  }

  /**
   * Re-scopes the client to another repository (a repo id, as `repos()` lists it).
   *
   * Every later repo-scoped request carries it, the page address follows, and each
   * change socket {@link ApiClient.connect} opened is closed and reopened on the
   * new repository. The caller resets whatever it kept per space.
   */
  useRepo(repo: string): void {
    if (this.#forced && this.#repo === repo) {
      return;
    }
    this.#repo = repo;
    this.#shown = repo;
    this.#forced = true;
    pinRepoInAddress(repo, true);
    for (const socket of [...this.#sockets]) {
      socket.reopen();
    }
  }

  /** `GET /api/asks`: every ask still waiting for the person. */
  asks(): Promise<AskListDto> {
    return this.#get<AskListDto>("/api/asks");
  }

  /** `GET /api/graph`: where dagr is and the command that draws the run. */
  graph(): Promise<GraphDto> {
    return this.#get<GraphDto>("/api/graph");
  }

  /**
   * `GET /api/graph/run`: the run document dagr draws, verbatim.
   *
   * It is the same `<repo>/.dagr/run.json` the Herdr window's graph block hands
   * to `dagr view`, not one of the service's DTOs, so the answer is read with
   * `parseRunDocument` (`./rundoc`) rather than trusted to be one shape.
   */
  graphRun(): Promise<unknown> {
    return this.#get<unknown>("/api/graph/run");
  }

  /** `GET /api/settings`: every setting, its value and where it came from. */
  settings(): Promise<SettingsDto> {
    return this.#get<SettingsDto>("/api/settings");
  }

  /** `GET /api/roster`: the programs a role may run, with their models. */
  roster(): Promise<RosterDto> {
    return this.#get<RosterDto>("/api/roster");
  }

  /** `GET /api/prompts`: the role prompts this machine has. */
  prompts(): Promise<PromptListDto> {
    return this.#get<PromptListDto>("/api/prompts");
  }

  /** `GET /api/prompts/{id}`: one prompt's words. */
  prompt(id: string): Promise<PromptDto> {
    return this.#get<PromptDto>(`/api/prompts/${encodeURIComponent(id)}`);
  }

  /** `GET /api/tunnels`: whether a tunnel is up, where, and what could be started. */
  tunnels(): Promise<TunnelStatusDto> {
    return this.#get<TunnelStatusDto>("/api/tunnels");
  }

  /** `GET /api/updates`: the installed version, a newer release and the last check. */
  updates(): Promise<UpdatesDto> {
    return this.#get<UpdatesDto>("/api/updates");
  }

  /** `GET /api/sessions`: every signed-in device, with this one marked. */
  sessions(): Promise<SessionListDto> {
    return this.#get<SessionListDto>("/api/sessions");
  }

  /** `GET /api/tasks/{id}/changes`: the task's branch against its base. */
  taskChanges(id: string): Promise<TaskChangesDto> {
    return this.#get<TaskChangesDto>(`/api/tasks/${encodeURIComponent(id)}/changes`);
  }

  /** `GET /api/chat`: a space's conversation after `since`. */
  chat(space: string, since = "", before = ""): Promise<ChatDto> {
    const query = new URLSearchParams({ space });
    if (since !== "") {
      query.set("since", since);
    }
    if (before !== "") {
      query.set("before", before);
    }
    return this.#get<ChatDto>(`/api/chat?${query.toString()}`);
  }

  // --- writes -------------------------------------------------------------

  /** `POST /api/action`: one action from the closed union. */
  action(action: Action): Promise<ActionReply> {
    return this.#write<ActionReply>("/api/action", action);
  }

  /** `POST /api/asks/answer`: answer one ask. */
  answerAsk(body: AnswerAsk): Promise<AskReply> {
    return this.#write<AskReply>("/api/asks/answer", body);
  }

  /** `POST /api/tasks`: add a task, as `shprd agent task add` does. */
  addTask(body: NewTaskDto, options: { inlineReauth?: boolean } = {}): Promise<ActionReply> {
    return this.#write<ActionReply>("/api/tasks", body, options.inlineReauth);
  }

  /** `POST /api/chat/answer`: answer the question a space's terminal waits on (the service presses the keys). */
  answerChat(body: ChatAnswerDto, options: { inlineReauth?: boolean } = {}): Promise<ChatAnswerReply> {
    return this.#write<ChatAnswerReply>("/api/chat/answer", body, options.inlineReauth);
  }

  /** `POST /api/chat`: type one turn into a space's agent. */
  sendChat(body: ChatSendDto, options: { inlineReauth?: boolean } = {}): Promise<ChatSendReply> {
    return this.#write<ChatSendReply>("/api/chat", body, options.inlineReauth);
  }

  /**
   * `POST /api/coordinator/restart`: end the coordinator and start it again from
   * its role, in the same tab. A new program or model reaches a running
   * coordinator only this way.
   */
  async restartCoordinator(): Promise<void> {
    await this.#request<void>("POST", "/api/coordinator/restart", { body: {} });
  }

  /** `POST /api/release-flow`: confirm or dismiss the release flow read from the repository's docs. */
  answerReleaseFlow(
    answer: "confirm" | "dismiss",
    options: { inlineReauth?: boolean } = {},
  ): Promise<SettingsWriteDto> {
    return this.#write<SettingsWriteDto>("/api/release-flow", { answer }, options.inlineReauth);
  }

  /** `PUT /api/settings`: write one settings key. */
  putSetting(body: SettingsPutDto): Promise<SettingsWriteDto> {
    return this.#request<SettingsWriteDto>("PUT", "/api/settings", { body });
  }

  /** `PUT /api/prompts/{id}`: store the person's words over a prompt. */
  putPrompt(id: string, body: PromptPutDto): Promise<PromptDto> {
    return this.#request<PromptDto>("PUT", `/api/prompts/${encodeURIComponent(id)}`, {
      body,
    });
  }

  /** `DELETE /api/prompts/{id}`: put the shipped words back. */
  resetPrompt(id: string): Promise<PromptDto> {
    return this.#request<PromptDto>("DELETE", `/api/prompts/${encodeURIComponent(id)}`);
  }

  /**
   * `POST /api/tunnels/start`: start one tunnel.
   *
   * It answers once the tunnel is up or has failed, which can take most of a
   * minute. A public provider with no password set is refused in words (`409`).
   */
  startTunnel(body: TunnelStartRequest = {}): Promise<TunnelStatusDto> {
    return this.#write<TunnelStatusDto>("/api/tunnels/start", body);
  }

  /** `POST /api/updates/check`: ask GitHub now (Check now); answers the page. */
  checkUpdates(): Promise<UpdatesDto> {
    return this.#write<UpdatesDto>("/api/updates/check", {});
  }

  /** `GET /api/password`: whether a login password is set (never the password). */
  passwordState(): Promise<{ set: boolean }> {
    return this.#get<{ set: boolean }>("/api/password");
  }

  /** `POST /api/password`: sets the first login password, so a remote Accept can be signed in. */
  setPassword(password: string): Promise<{ ok: boolean }> {
    return this.#write<{ ok: boolean }>("/api/password", { password });
  }

  /** `POST /api/tunnels/stop`: stop the tunnel; fine when none is up. */
  stopTunnel(): Promise<TunnelStatusDto> {
    return this.#write<TunnelStatusDto>("/api/tunnels/stop", {});
  }

  /** `DELETE /api/sessions/{id}`: signs one device out. Needs a fresh password. */
  revokeSession(id: string): Promise<LogoutReply> {
    return this.#request<LogoutReply>("DELETE", `/api/sessions/${encodeURIComponent(id)}`);
  }

  // --- the socket ---------------------------------------------------------

  /**
   * `GET /api/ws`: the change notices, pushed.
   *
   * A message whose `type` this build does not know is ignored, never an error:
   * a phone that has not reloaded must keep working when the box updates
   * (M7d §4.5 rule 6). The session cookie travels with the handshake; the
   * service checks the upgrade's `Origin` as it does for every write.
   */
  connect(handlers: SocketHandlers): Socket {
    const Ctor = this.#WebSocket;
    if (!Ctor) {
      throw new ApiError(0, "unsupported", "this browser has no WebSocket");
    }
    let closed = false;
    const open = (): WebSocketLike => {
      const socket = new Ctor(this.#socketUrl());
      socket.onopen = () => handlers.open?.();
      socket.onclose = () => handlers.close?.();
      socket.onerror = () => handlers.close?.();
      socket.onmessage = (event) => {
        const message = parseMessage(event.data);
        if (!message) {
          return;
        }
        switch (message.type) {
          case "hello":
            handlers.hello?.(message);
            break;
          case "change":
            handlers.change?.(message.change);
            break;
          case "pong":
            break;
          default:
            // Forward compatibility: a newer service may send a kind this build
            // has never heard of. Ignoring it is the whole point of the union
            // being open on the wire.
            break;
        }
      };
      return socket;
    };
    let socket = open();
    const handle = {
      reopen: () => {
        if (closed) return;
        // The old socket belongs to the old repository: let it go quietly.
        socket.onopen = socket.onclose = socket.onerror = socket.onmessage = null;
        socket.close();
        socket = open();
      },
    };
    this.#sockets.add(handle);
    return {
      send: (message) => {
        socket.send(JSON.stringify(message));
      },
      close: () => {
        closed = true;
        this.#sockets.delete(handle);
        socket.close();
      },
    };
  }

  /**
   * `GET /api/terminal`: watch one space's pane, and type into it on demand.
   *
   * The space is the only thing in the URL: the session cookie travels with the
   * handshake, and no token is ever put in a query string. The caller decides
   * when to reconnect; this opens exactly one socket.
   */
  terminal(space: string, handlers: TerminalHandlers): TerminalSocket {
    const Ctor = this.#WebSocket;
    if (!Ctor) {
      throw new ApiError(0, "unsupported", "this browser has no WebSocket");
    }
    const query = new URLSearchParams({ space });
    const socket = new Ctor(`${this.#socketUrl().replace(/\/api\/ws(\?.*)?$/, "")}${scopedPath(`/api/terminal?${query.toString()}`, this.#repo ?? null, this.#forced)}`);
    socket.onopen = () => handlers.open?.();
    socket.onclose = (event) => handlers.close?.(event?.code ?? 0);
    socket.onerror = () => {
      // A refused handshake fires `error` and then `close`; the close carries
      // the outcome, so this only keeps the browser from logging it unhandled.
    };
    socket.onmessage = (event) => {
      const message = parseTerminalMessage(event.data);
      if (message) {
        handlers.message?.(message);
      }
    };
    return {
      send: (message) => socket.send(JSON.stringify(message)),
      close: () => socket.close(),
    };
  }

  // --- internals ----------------------------------------------------------

  #get<T>(path: string): Promise<T> {
    return this.#request<T>("GET", path);
  }

  #write<T>(path: string, body: unknown, inlineReauth = false): Promise<T> {
    return this.#request<T>("POST", path, { body, inlineReauth });
  }

  async #request<T>(
    method: string,
    path: string,
    options: { body?: unknown; signOut?: boolean; inlineReauth?: boolean } = {},
  ): Promise<T> {
    const response = await this.#send(method, path, options.body);
    // A conditional read whose answer is the one held: no body.
    if (response.status === NOT_MODIFIED) {
      return undefined as T;
    }
    if (!response.ok) {
      throw await this.#failure(response, options.signOut ?? true, options.inlineReauth ?? false);
    }
    if (response.status === NO_CHANGE) {
      return undefined as T;
    }
    const text = await response.text();
    if (text === "") {
      return undefined as T;
    }
    return JSON.parse(text) as T;
  }

  /**
   * The repository the page was showing, else the first `GET /api/repos` lists; kept.
   * The one the page showed is the last one a reply named (`#shown`), so a second
   * repository registered while the page is open never moves the view.
   */
  async #firstRepo(): Promise<string | null> {
    try {
      const response = await this.#fetch(`${this.#base}/api/repos`, {
        headers: { accept: "application/json" },
        credentials: "same-origin",
      });
      const body = (await response.json()) as { repos?: { id: string; folder?: string }[] };
      const list = body.repos ?? [];
      const shown = this.#shown;
      const same = shown ? list.find((repo) => repo.id === shown || repo.folder === shown) : undefined;
      this.#repo = same?.id ?? list[0]?.id ?? null;
    } catch {
      // One failed lookup must not stick: `undefined` is "not asked yet", so the
      // next refused request asks again instead of every later one being refused
      // until a reload (ND10).
      this.#repo = undefined;
      return null;
    }
    return this.#repo ?? null;
  }

  async #send(method: string, path: string, body: unknown): Promise<Response> {
    const headers: Record<string, string> = { accept: "application/json" };
    if (body !== undefined) {
      headers["content-type"] = "application/json";
    }
    if (method !== "GET" && method !== "HEAD") {
      headers[WRITE_HEADER] = "1";
    }
    try {
      const call = () =>
        this.#fetch(`${this.#base}${scopedPath(path, this.#repo ?? null, this.#forced)}`, {
          method,
          headers,
          credentials: "same-origin",
          ...(body === undefined ? {} : { body: JSON.stringify(body) }),
        });
      const first = await call();
      // Several repositories are served and the page named none: it shows the
      // first one the service lists, and asks again. Only that one refusal
      // (the service decides the repository before it acts, so nothing ran)
      // triggers the lookup; any other 400 is the caller's own.
      if (
        first.status === 400 &&
        this.#repo === undefined &&
        REPO_ROUTES.test(path) &&
        (await isRepoRefusal(first))
      ) {
        const pick = await this.#firstRepo();
        if (pick) {
          pinRepoInAddress(pick);
          return await call();
        }
      }
      return first;
    } catch (cause) {
      throw new ApiError(
        0,
        "network",
        cause instanceof Error ? cause.message : "the service could not be reached",
      );
    }
  }

  async #failure(response: Response, signOut = true, inlineReauth = false): Promise<ApiError> {
    const error = await readError(response);
    if (error.code === "reauth") {
      // A caller that asks for the password in its own small field opens no full-page prompt.
      if (!inlineReauth) {
        this.#emit(this.#reauth);
      }
    } else if (signOut && error.signsOut) {
      this.#emit(this.#unauthorized);
    }
    return error;
  }

  #emit(listeners: Set<() => void>): void {
    for (const listener of listeners) {
      listener();
    }
  }

  #socketUrl(): string {
    if (this.#base !== "") {
      return `${this.#base.replace(/^http/, "ws")}${scopedPath("/api/ws", this.#repo ?? null, this.#forced)}`;
    }
    const location = globalThis.location;
    const scheme = location?.protocol === "https:" ? "wss:" : "ws:";
    const host = location?.host ?? "127.0.0.1";
    return `${scheme}//${host}${scopedPath("/api/ws", this.#repo ?? null, this.#forced)}`;
  }
}

/** What a terminal socket tells its page. */
export interface TerminalHandlers {
  /** The socket opened. */
  open?: () => void;
  /** One message from the service. */
  message?: (message: TerminalServerMsg) => void;
  /** The socket closed; `code` is the WebSocket close code, `0` when unknown. */
  close?: (code: number) => void;
}

/** The page's end of a terminal socket. */
export interface TerminalSocket {
  /** Sends one message. */
  send(message: TerminalClientMsg): void;
  /** Closes the socket; safe to call twice. */
  close(): void;
}

/** Turns one terminal frame into a message, or `null` when it is not one. */
function parseTerminalMessage(data: unknown): TerminalServerMsg | null {
  if (typeof data !== "string") {
    return null;
  }
  try {
    const value: unknown = JSON.parse(data);
    if (typeof value === "object" && value !== null && typeof (value as { type?: unknown }).type === "string") {
      return value as TerminalServerMsg;
    }
  } catch {
    // Not JSON: not ours.
  }
  return null;
}

/** Turns one socket frame into a message, or `null` when it is not one. */
function parseMessage(data: unknown): WsMessage | null {
  if (typeof data !== "string") {
    return null;
  }
  try {
    const message: unknown = JSON.parse(data);
    if (
      typeof message === "object" &&
      message !== null &&
      "type" in message &&
      typeof (message as { type: unknown }).type === "string"
    ) {
      return message as WsMessage;
    }
    return null;
  } catch {
    return null;
  }
}

/**
 * Reads a refusal body, with the rate limit's `Retry-After`.
 *
 * The body is the service's `ErrorBody`; a proxy can answer HTML instead, and
 * then the status line is all there is to say.
 */
async function readError(response: Response): Promise<ApiError> {
  const retryAfter = retryAfterSeconds(response.headers.get("retry-after"));
  const body = (await response.json().catch(() => null)) as {
    code?: unknown;
    message?: unknown;
  } | null;
  const code =
    typeof body?.code === "string"
      ? body.code
      : response.status === 429
        ? "rate_limited"
        : "unsupported";
  const message =
    typeof body?.message === "string"
      ? body.message
      : `the service answered ${response.status}`;
  return new ApiError(
    response.status,
    code,
    message,
    retryAfter === undefined ? undefined : retryAfter,
  );
}

/** `Retry-After` as seconds; the header may also be an HTTP date, which we skip. */
function retryAfterSeconds(value: string | null): number | undefined {
  if (value === null) {
    return undefined;
  }
  const seconds = Number(value.trim());
  return Number.isFinite(seconds) && seconds >= 0 ? seconds : undefined;
}
