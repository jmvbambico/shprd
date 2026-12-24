// Remote: the tunnel, the link behind it, the devices signed in, and logging out.
//
// Everything here is the service's word. The tunnel is `GET /api/tunnels` (and
// its start and stop); the devices are `GET /api/sessions`. A service too old to
// have a route answers `404`, and the section says it is not available rather
// than pretending to be empty. Nothing here logs or stores a link: it lives in
// component state for as long as the page is open, and is masked until the
// person asks to see it.

import { useCallback, useEffect, useRef, useState } from "react";

import { ApiError, type ApiClient } from "../api/client";
import type { SessionListDto, TunnelStatusDto } from "../gen";
import { Icon } from "../icons";
import { Dropdown } from "./Dropdown";
import { reason } from "./useSettings";

/** How a section's read stands. */
type Load<T> =
  | { state: "loading" }
  | { state: "unavailable" }
  | { state: "error"; message: string }
  | { state: "data"; data: T };

/** Reads one route, mapping a `404` to "not available". */
function useLoad<T>(read: () => Promise<T>): [Load<T>, (data: T) => void, () => void] {
  const [load, setLoad] = useState<Load<T>>({ state: "loading" });
  const alive = useRef(true);
  const readRef = useRef(read);
  readRef.current = read;

  const reload = useCallback(() => {
    readRef
      .current()
      .then((data) => {
        if (alive.current) {
          setLoad({ state: "data", data });
        }
      })
      .catch((error: unknown) => {
        if (!alive.current) {
          return;
        }
        if (error instanceof ApiError && error.status === 404) {
          setLoad({ state: "unavailable" });
        } else {
          setLoad({ state: "error", message: reason(error) });
        }
      });
  }, []);

  useEffect(() => {
    alive.current = true;
    reload();
    return () => {
      alive.current = false;
    };
  }, [reload]);

  return [load, (data) => setLoad({ state: "data", data }), reload];
}

/** The link with its secret part hidden: the scheme and the last label remain. */
export function maskLink(link: string): string {
  const match = /^(https?:\/\/)([^/]+)(.*)$/.exec(link);
  if (!match) {
    return "••••••••";
  }
  const host = match[2] ?? "";
  const dot = host.indexOf(".");
  const rest = dot > 0 ? host.slice(dot) : "";
  return `${match[1] ?? ""}••••••${rest}/••••`;
}

/** "5 min ago" for a time in epoch seconds. */
export function ago(seconds: number, now = Date.now() / 1000): string {
  const gap = Math.max(0, Math.round(now - seconds));
  if (gap < 60) {
    return "just now";
  }
  if (gap < 3600) {
    return `${Math.floor(gap / 60)} min ago`;
  }
  if (gap < 86_400) {
    return `${Math.floor(gap / 3600)} h ago`;
  }
  return `${Math.floor(gap / 86_400)} d ago`;
}

/** The Remote page. */
export function RemotePage({
  client,
  onSignedOut,
}: {
  client: ApiClient;
  onSignedOut: () => void;
}) {
  return (
    <div className="spage" data-page="remote">
      <h2 className="spage-title">Remote</h2>
      <TunnelSection client={client} />
      <SessionsSection client={client} onSignedOut={onSignedOut} />
      <LogoutSection client={client} onSignedOut={onSignedOut} />
      <p className="snote chain-note">
        Anyone with the link can reach shprd, so the link stays hidden until you choose to show it.
      </p>
    </div>
  );
}

/** An error in the Agents page's style: a red box with the service's own sentence. */
function Refusal({ text }: { text: string }) {
  return (
    <div className="refusal" role="alert">
      <div className="refusal-text">{text}</div>
    </div>
  );
}

/** A section heading with its first lines. */
function Heading({ id, title }: { id: string; title: string }) {
  return (
    <h3 id={id} className="rsection-title">
      {title}
    </h3>
  );
}

/** The words the Provider list shows for each provider's id. */
const PROVIDER_LABELS: Record<string, string> = {
  local: "Default (local)",
  cloudflared: "Cloudflared",
  ngrok: "Ngrok",
  tailscale: "Tailscale",
  tunnl: "Tunnl",
};

/** A provider's name as the list shows it. */
export function providerLabel(id: string): string {
  return PROVIDER_LABELS[id] ?? id;
}

/** What the page says about the provider picked, in plain words. */
export function providerNote(id: string, passwordSet: boolean, needsPassword: boolean): string {
  if (needsPassword && !passwordSet) {
    return id === "local"
      ? "Default (local) opens the web app on this computer’s local network address, so a phone on the same network can use it. It needs a login password first: set one on the desktop, under Login password."
      : `${providerLabel(id)} needs a login password first: set one on the desktop, under Login password.`;
  }
  if (id === "local") {
    return "Anyone on the same network can reach the login page at this computer’s local address; they still need the login password.";
  }
  return "";
}

/** "cloudflared 2026.12.0": the program name once, the build stamp dropped. */
export function versionLine(provider: string, version?: string): string {
  const first = (version ?? "").split("\n")[0] ?? "";
  let rest = first.replace(/\s*\(.*$/, "").trim();
  if (rest.toLowerCase().startsWith(provider.toLowerCase())) {
    rest = rest.slice(provider.length).trim();
  }
  rest = rest.replace(/^version\s+/i, "").trim();
  return rest ? `${provider} ${rest}` : provider;
}

/** How long the QR stays open, and how long "Copied" shows. */
const QR_MS = 60_000;
const COPIED_MS = 2_000;
/** How often the tunnel is read again, so a changed link or a dead service shows. */
const POLL_MS = 15_000;

function TunnelSection({ client }: { client: ApiClient }) {
  const [load, set, reload] = useLoad(() => client.tunnels());
  // The last good read: when a later read fails the page keeps showing it, dimmed,
  // as "Not checked" rather than pretending to know.
  const lastGood = useRef<{ status: TunnelStatusDto; seen: number } | null>(null);
  if (load.state === "data") {
    if (lastGood.current?.status !== load.data) {
      lastGood.current = { status: load.data, seen: Date.now() / 1000 };
    }
  }
  const [provider, setProvider] = useState<string | null>(null);
  const [busy, setBusy] = useState<"start" | "stop" | null>(null);
  const [refusal, setRefusal] = useState<string | null>(null);
  const [revealed, setRevealed] = useState(false);
  const [qrOpen, setQrOpen] = useState(false);
  const [changed, setChanged] = useState(false);
  const [copied, setCopied] = useState(false);
  const [confirmStop, setConfirmStop] = useState(false);

  const status = load.state === "data" ? load.data : null;
  const link = status?.on ? (status.link ?? null) : null;

  // A new link (a restart hands out a new address) hides the link and the QR.
  const previousLink = useRef<string | null>(null);
  useEffect(() => {
    if (previousLink.current !== null && previousLink.current !== link) {
      setRevealed(false);
      setQrOpen(false);
      setChanged(link !== null);
    }
    previousLink.current = link;
  }, [link]);

  // The QR closes itself after a minute.
  useEffect(() => {
    if (!qrOpen) {
      return undefined;
    }
    const timer = setTimeout(() => setQrOpen(false), QR_MS);
    return () => clearTimeout(timer);
  }, [qrOpen]);

  useEffect(() => {
    const timer = setInterval(reload, POLL_MS);
    return () => clearInterval(timer);
  }, [reload]);

  useEffect(() => {
    if (!copied) {
      return undefined;
    }
    const timer = setTimeout(() => setCopied(false), COPIED_MS);
    return () => clearTimeout(timer);
  }, [copied]);

  async function act(kind: "start" | "stop", chosen: string) {
    setBusy(kind);
    setRefusal(null);
    setConfirmStop(false);
    try {
      const next =
        kind === "start" ? await client.startTunnel({ provider: chosen }) : await client.stopTunnel();
      set(next);
      setRevealed(false);
      setQrOpen(false);
      setChanged(false);
    } catch (error) {
      // The service's own sentence: a public tunnel with no password is refused in
      // words that say so, and the person needs those words.
      setRefusal(reason(error));
    } finally {
      setBusy(null);
    }
  }

  async function copy() {
    if (!link) {
      return;
    }
    try {
      await navigator.clipboard.writeText(link);
      setCopied(true);
    } catch {
      setRefusal("The link could not be copied. Reveal it and copy it by hand.");
    }
  }

  const stale = load.state === "error" && lastGood.current !== null;
  const shown = status ?? (stale ? (lastGood.current?.status ?? null) : null);

  return (
    <section className="rsection" aria-labelledby="remote-tunnel">
      {shown === null ? <Heading id="remote-tunnel" title="Tunnel" /> : null}
      {load.state === "loading" ? <p className="snote">Reading the tunnel…</p> : null}
      {load.state === "unavailable" ? (
        <p className="snote">Tunnels are not available on this service.</p>
      ) : null}
      {load.state === "error" && !stale ? <Refusal text={load.message} /> : null}
      {shown !== null ? (
        <TunnelBody
          status={shown}
          stale={stale ? (lastGood.current?.seen ?? 0) : null}
          onCheck={reload}
          provider={provider ?? shown.default_provider}
          onProvider={setProvider}
          busy={busy}
          refusal={refusal}
          revealed={revealed}
          qrOpen={qrOpen}
          changed={changed}
          copied={copied}
          confirmStop={confirmStop}
          onReveal={() => setRevealed((value) => !value)}
          onCopy={() => void copy()}
          onQr={() => {
            setChanged(false);
            setQrOpen((value) => !value);
          }}
          onStart={() => void act("start", provider ?? shown.default_provider)}
          onAskStop={() => setConfirmStop(true)}
          onCancelStop={() => setConfirmStop(false)}
          onStop={() => void act("stop", "")}
        />
      ) : null}
    </section>
  );
}

function TunnelBody({
  status,
  stale,
  onCheck,
  provider,
  onProvider,
  busy,
  refusal,
  revealed,
  qrOpen,
  changed,
  copied,
  confirmStop,
  onReveal,
  onCopy,
  onQr,
  onStart,
  onAskStop,
  onCancelStop,
  onStop,
}: {
  status: TunnelStatusDto;
  /** When the last good read was (epoch seconds), if the latest read failed. */
  stale: number | null;
  onCheck: () => void;
  provider: string;
  onProvider: (id: string) => void;
  busy: "start" | "stop" | null;
  refusal: string | null;
  revealed: boolean;
  qrOpen: boolean;
  changed: boolean;
  copied: boolean;
  confirmStop: boolean;
  onReveal: () => void;
  onCopy: () => void;
  onQr: () => void;
  onStart: () => void;
  onAskStop: () => void;
  onCancelStop: () => void;
  onStop: () => void;
}) {
  const starting = status.starting || busy === "start";
  const chosen = status.providers.find((entry) => entry.id === provider);
  const showLink = status.on && Boolean(status.link);
  const failed = !status.on && !starting && Boolean(status.why);
  const state = stale !== null ? "stale" : status.on ? "on" : starting ? "starting" : failed ? "failed" : "off";
  const pill =
    state === "stale"
      ? `Not checked · last seen ${ago(stale ?? 0)}`
      : state === "on"
        ? `On · ${status.provider ?? "tunnel"}`
        : state === "starting"
          ? "Starting…"
          : state === "failed"
            ? "Failed"
            : "Off";
  const tone = state === "on" ? "tone-green" : state === "failed" ? "tone-red" : state === "stale" ? "tone-yellow" : "";
  return (
    <div className="tunnel" data-tunnel={state}>
      <div className="thead">
        <h3 id="remote-tunnel" className="rsection-title">
          Tunnel
        </h3>
        <span className="tpill" data-status={state}>
          <span className={`dot ${tone}`} aria-hidden="true" />
          {pill}
        </span>
        <span className="tgrow" />
        {stale !== null ? null : status.on ? (
          confirmStop ? null : (
            <button type="button" className="btn" disabled={busy !== null} onClick={onAskStop}>
              {busy === "stop" ? "Stopping…" : "Stop tunnel"}
            </button>
          )
        ) : (
          <button type="button" className="btn" disabled={starting} onClick={onStart}>
            {starting ? "Starting…" : failed ? "Try again" : "Start tunnel"}
          </button>
        )}
      </div>
      {confirmStop ? (
        <div className="tconfirm" role="alertdialog" aria-label="Stop the tunnel">
          <span>Stop the tunnel? This page will stop working.</span>
          <button type="button" className="btn" disabled={busy !== null} onClick={onStop}>
            Stop tunnel
          </button>
          <button type="button" className="btn" onClick={onCancelStop}>
            Cancel
          </button>
        </div>
      ) : null}
      {state === "starting" ? (
        <p className="snote">Waiting for {status.provider ?? provider} to hand out a link.</p>
      ) : null}

      {showLink ? (
        <div className="linkcard" data-stale={stale !== null}>
          <div className="linkrow">
            <span className="linklabel">Link</span>
            <code className="link-text" data-revealed={revealed}>
              {revealed ? status.link : maskLink(status.link ?? "")}
            </code>
            <span className="tgrow" />
            <button type="button" className="btn sm icon-btn" aria-pressed={revealed} aria-label={revealed ? "Hide" : "Reveal"} title={revealed ? "Hide" : "Reveal"} disabled={stale !== null} onClick={onReveal}>
              <Icon name={revealed ? "eyeOff" : "eye"} />
            </button>
            <button type="button" className="btn sm icon-btn" aria-label={copied ? "Copied" : "Copy"} title={copied ? "Copied" : "Copy"} disabled={stale !== null} onClick={onCopy}>
              <Icon name={copied ? "check" : "copy"} />
            </button>
            <button type="button" className="btn sm icon-btn" aria-expanded={qrOpen} aria-label={qrOpen ? "Hide QR" : "Show QR"} title={qrOpen ? "Hide QR" : "Show QR"} disabled={stale !== null || !status.qr_svg} onClick={onQr}>
              <Icon name="qr" />
            </button>
          </div>
          <p className="snote">Anyone with this link reaches the login page. Share it only with yourself.</p>
          {copied ? <p className="snote">The link is on your clipboard. Clear it when you are done.</p> : null}
          {changed ? <p className="snote">The link changed. Show it again.</p> : null}
          {!status.password_set ? (
            <p className="snote">
              No login password is set, so nobody can sign in through this link yet. Set one on the desktop.
            </p>
          ) : null}
          {qrOpen && status.qr_svg ? (
            <div className="qrbox">
              <img
                className="qr"
                alt="QR code for the link"
                src={`data:image/svg+xml;charset=utf-8,${encodeURIComponent(status.qr_svg)}`}
              />
              <p className="snote">
                Scan with your phone’s camera. Anyone who sees this code can reach the login page.
              </p>
            </div>
          ) : null}
        </div>
      ) : null}
      {stale !== null ? (
        <p className="snote">
          <button type="button" className="link" onClick={onCheck}>
            Check again
          </button>
        </p>
      ) : null}
      {status.on && status.provider ? (
        <p className="snote" data-line="version">
          {versionLine(status.provider, status.version)}
          {status.at > 0 ? ` · started ${ago(status.at)}` : ""}
        </p>
      ) : null}
      {!status.on && status.why ? <Refusal text={status.why} /> : null}
      {status.tailnet_user ? (
        <p className="snote">Signed in through Tailscale as {status.tailnet_user}.</p>
      ) : null}

      {!status.on ? (
        <div className="srow" data-row="provider">
          <div className="srow-main">
            <div className="srow-words">
              <div className="srow-title">Provider</div>
              <div className="srow-about">What carries the tunnel.</div>
            </div>
            <div className="srow-control">
              <Dropdown
                label="Provider"
                value={provider}
                disabled={starting}
                options={status.providers.map((entry) => ({
                  id: entry.id,
                  label: providerLabel(entry.id),
                }))}
                onPick={onProvider}
              />
            </div>
          </div>
        </div>
      ) : null}
      {!status.on && providerNote(provider, status.password_set, chosen?.needs_password === true) ? (
        <p className="snote" data-line="provider-note">
          {providerNote(provider, status.password_set, chosen?.needs_password === true)}
        </p>
      ) : null}
      {refusal !== null ? <Refusal text={refusal} /> : null}
      <section className="rsection" aria-labelledby="remote-password" data-row="password">
        <Heading id="remote-password" title="Login password" />
        <p className="snote">Set on the desktop</p>
      </section>
    </div>
  );
}

function SessionsSection({
  client,
  onSignedOut,
}: {
  client: ApiClient;
  onSignedOut: () => void;
}) {
  const [load, , reload] = useLoad<SessionListDto>(() => client.sessions());
  const [refusal, setRefusal] = useState<string | null>(null);
  const [revoking, setRevoking] = useState<string | null>(null);

  async function revoke(id: string, here: boolean) {
    setRevoking(id);
    setRefusal(null);
    try {
      await client.revokeSession(id);
      if (here) {
        // This device's own session is gone: the app shows the login screen now,
        // not after the next request happens to fail.
        onSignedOut();
        return;
      }
      reload();
    } catch (error) {
      setRefusal(reason(error));
    } finally {
      setRevoking(null);
    }
  }

  return (
    <section className="rsection" aria-labelledby="remote-sessions">
      <Heading id="remote-sessions" title="Signed-in devices" />
      {load.state === "loading" ? <p className="snote">Reading the devices…</p> : null}
      {load.state === "unavailable" ? (
        <p className="snote">The list of signed-in devices is not available on this service.</p>
      ) : null}
      {load.state === "error" ? <Refusal text={load.message} /> : null}
      {load.state === "data" && load.data.sessions.length === 0 ? (
        <p className="snote">
          No devices yet. A phone or computer shows up here once it has logged in.
        </p>
      ) : null}
      {load.state === "data" && load.data.sessions.length > 0
        ? load.data.sessions.map((session) => {
            const here = session.id === load.data.current;
            return (
              <div key={session.id} className="srow" data-session={session.id}>
                <div className="srow-main">
                  <div className="srow-words">
                    <div className="srow-title">
                      {session.label}
                      {here ? <span className="badge">this device</span> : null}
                      {session.remember ? <span className="badge">remembered</span> : null}
                    </div>
                    <div className="srow-about">Last seen {ago(session.last_seen)}</div>
                  </div>
                  <div className="srow-control">
                    <button
                      type="button"
                      className="btn"
                      aria-label={`Revoke ${session.label} (${session.id})`}
                      disabled={revoking !== null}
                      onClick={() => void revoke(session.id, here)}
                    >
                      {revoking === session.id ? "Signing out…" : here ? "Sign out" : "Sign out device"}
                    </button>
                  </div>
                </div>
              </div>
            );
          })
        : null}
      {refusal !== null ? <Refusal text={refusal} /> : null}
    </section>
  );
}

function LogoutSection({
  client,
  onSignedOut,
}: {
  client: ApiClient;
  onSignedOut: () => void;
}) {
  const [busy, setBusy] = useState(false);
  async function logout() {
    setBusy(true);
    try {
      await client.logout();
    } catch {
      // A failed logout still shows the login screen; the session ends by expiry
      // or by `shprd web sessions --revoke`.
    }
    onSignedOut();
  }
  return (
    <section className="rsection" aria-labelledby="remote-logout">
      <Heading id="remote-logout" title="This device" />
      <div className="srow" data-row="logout">
        <div className="srow-main">
          <div className="srow-words">
            <div className="srow-title">Log out</div>
            <div className="srow-about">Sign out of shprd on this device.</div>
          </div>
          <div className="srow-control">
            <button type="button" className="btn" disabled={busy} onClick={() => void logout()}>
              Log out
            </button>
          </div>
        </div>
      </div>
    </section>
  );
}
