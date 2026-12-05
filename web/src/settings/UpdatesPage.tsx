// Updates: the installed version, whether a newer release is out, What's new,
// Check now, and when shprd last looked. Auto-update is shown but never changed
// here: it starts a program on the person's machine, so it is set on the desktop.
//
// Everything is the service's word (`GET /api/updates`); a failed check says
// "Could not check" with when, and is never shown as "Up to date".

import { useCallback, useEffect, useRef, useState } from "react";

import { ApiError, type ApiClient } from "../api/client";
import type { UpdatesDto } from "../gen";
import { ago } from "./RemotePage";
import { Row, Switch } from "./rows";
import { reason } from "./useSettings";

/** The page's headline for one answer. */
export function headline(dto: UpdatesDto): string {
  if (dto.check_ok === false) {
    return "Could not check";
  }
  if (dto.available && dto.latest) {
    return `shprd ${dto.latest} is available`;
  }
  return dto.check_ok === true ? "Up to date" : "Not checked yet";
}

/** "Last checked 5 min ago", or "Could not check 5 min ago"; empty before the first. */
export function checkedLine(dto: UpdatesDto, now = Date.now() / 1000): string {
  if (dto.checked_at_ms === undefined) {
    return "Not checked yet";
  }
  const when = ago(dto.checked_at_ms / 1000, now);
  return dto.check_ok === false ? `Could not check ${when}` : `Last checked ${when}`;
}

/** The Updates page. */
export function UpdatesPage({ client }: { client: ApiClient }) {
  const [dto, setDto] = useState<UpdatesDto | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const [unavailable, setUnavailable] = useState(false);
  const [checking, setChecking] = useState(false);
  const alive = useRef(true);

  const read = useCallback(() => {
    client
      .updates()
      .then((next) => {
        if (alive.current) {
          setDto(next);
          setProblem(null);
        }
      })
      .catch((error: unknown) => {
        if (!alive.current) {
          return;
        }
        if (error instanceof ApiError && error.status === 404) {
          setUnavailable(true);
        } else {
          setProblem(reason(error));
        }
      });
  }, [client]);

  useEffect(() => {
    alive.current = true;
    read();
    return () => {
      alive.current = false;
    };
  }, [read]);

  async function checkNow() {
    setChecking(true);
    setProblem(null);
    try {
      const next = await client.checkUpdates();
      if (alive.current) {
        setDto(next);
      }
    } catch (error) {
      if (alive.current) {
        setProblem(reason(error));
      }
    } finally {
      if (alive.current) {
        setChecking(false);
      }
    }
  }

  if (unavailable) {
    return (
      <div className="spage" data-page="updates">
        <h2 className="spage-title">Updates</h2>
        <p className="snote">Updates are not available on this service.</p>
      </div>
    );
  }

  const failed = dto?.check_ok === false;
  return (
    <div className="spage" data-page="updates">
      <h2 className="spage-title">Updates</h2>
      {problem !== null ? (
        <div className="refusal" role="alert">
          <div className="refusal-text">{problem}</div>
        </div>
      ) : null}
      {dto === null ? (
        problem === null ? (
          <p className="snote">Reading the version…</p>
        ) : null
      ) : (
        <>
          <Row
            id="version"
            title="Installed version"
            about="The version this shprd is running."
            scopeId="you"
            control={<code className="link-text">{dto.installed}</code>}
          />
          <Row
            id="status"
            title={headline(dto)}
            about={checkedLine(dto)}
            scopeId="you"
            control={
              <span className="updates-actions">
                {dto.available && dto.notes_url ? (
                  <a className="btn" href={dto.notes_url} target="_blank" rel="noreferrer noopener">
                    What’s new
                  </a>
                ) : null}
                <button type="button" className="btn" disabled={checking} onClick={() => void checkNow()}>
                  {checking ? "Checking…" : "Check now"}
                </button>
              </span>
            }
            below={
              failed && dto.error ? (
                <p className="snote" data-line="error">
                  {dto.error}
                </p>
              ) : dto.note ? (
                <p className="snote" data-line="note">
                  {dto.note}
                </p>
              ) : null
            }
          />
          <Row
            id="auto"
            title="Auto-update"
            about="Upgrade shprd by itself when a newer release is out and no task is working."
            scopeId="you"
            control={<Switch label="Auto-update" on={dto.auto} onToggle={() => undefined} disabled />}
            below={<p className="snote">Set on the desktop: it starts a program on your machine.</p>}
          />
        </>
      )}
    </div>
  );
}
