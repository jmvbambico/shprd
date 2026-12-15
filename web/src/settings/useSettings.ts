// The settings dialog's state: what the service resolved, the writes in flight,
// and the refusal a write got.
//
// Every write goes through one queue, one key at a time, because the service
// takes one key per call and a second answer would overwrite the first's
// settings. A refusal is the service's own sentence, kept verbatim: a
// cross-vendor review is refused in words that name both roles and both vendors,
// and a person needs exactly those words.

import { useCallback, useEffect, useRef, useState } from "react";

import { ApiError, type ApiClient } from "../api/client";
import type { PromptListDto, RosterDto, SettingsDto, SettingsPutDto, SnapshotDto } from "../gen";
import { outcomeOf, type SettingValue } from "./model";
import {
  coordinatorRunning,
  foldSwitch,
  needsCoordinatorRestart,
  pickRefusal,
  priorInScope,
  restartNotice,
  type Write,
} from "./menu";

/**
 * How often the open dialog re-reads the settings and the prompt list, so
 * another window's write shows; not while the page is hidden.
 *
 * It used to be 10 s and four reads, one of them the roster, which starts every
 * installed program's model listing (audit D45). The roster is now read once per
 * client ([`rosterOnce`]) and whether a coordinator runs comes from the board the
 * shell already holds.
 */
export const POLL_MS = 30_000;

/** The roster each client read, once: a page reads it once and keeps it. */
const rosters = new WeakMap<object, Promise<RosterDto>>();

/** The client's roster, read on first use and kept; a failed read is tried again next time. */
export function rosterOnce(client: Pick<ApiClient, "roster">): Promise<RosterDto> {
  let read = rosters.get(client);
  if (read === undefined) {
    read = client.roster();
    rosters.set(client, read);
    read.catch(() => rosters.delete(client));
  }
  return read;
}

/** Whether the page is hidden (a background tab): nobody is looking. */
function hidden(): boolean {
  return typeof document !== "undefined" && document.visibilityState === "hidden";
}

/** How long "Saved" stays beside a write. */
export const SAVED_MS = 2100;

/** A refused write: the key it was about, and the service's words. */
export interface Refusal {
  /** The key (or `prompts.<id>`) that was refused. */
  key: string;
  /** The service's sentence, unedited. */
  text: string;
}

/** The words of a failure, for the person. */
export function reason(error: unknown): string {
  if (error instanceof ApiError) {
    return error.status === 0 ? "shprd serve is not running" : error.message;
  }
  return error instanceof Error ? error.message : "something went wrong";
}

/** What a refused program switch adds to the service's words: it was one write, so nothing changed. */
export function switchRefusal(key: string): string {
  const role = /^roles\.([^.]+)\./.exec(key)?.[1] ?? "the role";
  return `Nothing was changed: ${role} keeps its program.`;
}

/** What a write can carry: keys sent with it as one write, and the sentence to add after the service's words if it is refused. */
export interface WriteExtra {
  also?: Array<{ key: string; value: SettingValue }>;
  after?: string;
}

/** What the dialog reads and does. */
export interface SettingsState {
  /** The resolved settings, or null before the first answer. */
  settings: SettingsDto | null;
  /** The programs and their models. */
  roster: RosterDto | null;
  /** Reads the roster again (the server answers from its cache when it is fresh): a model menu opening. */
  reloadRoster: () => Promise<void>;
  /** The prompt list. */
  prompts: PromptListDto | null;
  /** Why nothing could be read, when nothing could. */
  failure: string | null;
  /** The last refused write. */
  refusal: Refusal | null;
  /** What the last accepted write did, in words. */
  saved: string | null;
  /** The key being written now. */
  writing: string | null;
  /**
   * Writes one key; `null` removes it so it inherits again.
   *
   * Resolves once the write has been answered, whether stored or refused.
   */
  write: (key: string, value: SettingValue, forRepo: boolean, undo?: boolean, extra?: WriteExtra) => Promise<boolean>;
  /**
   * Writes several keys as one choice (program, model, level…), stopping at the
   * first the service refuses, so a role is never left half switched.
   */
  writeAll: (writes: Write[], forRepo: boolean, pick?: { label: string; role: string }) => Promise<boolean>;
  /** Whether the inline "restart the coordinator" notice shows. */
  restartNotice: boolean;
  /** Whether a coordinator is running: the restart link shows then, changed or not. */
  coordinatorRunning: boolean;
  /** Clears the refusal and the saved word. */
  clearNotices: () => void;
  /** Restarts the coordinator; the service's sentence when it cannot, else null. */
  restartCoordinator: () => Promise<string | null>;
  /** Reads the prompt list again. */
  reloadPrompts: () => Promise<void>;
  /** Sets the prompt list directly (after an edit or a reset). */
  setPrompts: (list: PromptListDto) => void;
  /** Records a refusal from outside the settings keys (a prompt write). */
  refuse: (key: string, error: unknown) => void;
  /** Records a saved word from outside the settings keys. */
  say: (text: string) => void;
}

/** Reads the settings, the roster and the prompt list, and owns the write queue. */
export function useSettings(client: ApiClient, board?: Pick<SnapshotDto, "live_agents"> | null): SettingsState {
  const [settings, setSettingsState] = useState<SettingsDto | null>(null);
  // The latest settings, for a choice that needs what a write left behind before its next one.
  const settingsRef = useRef<SettingsDto | null>(null);
  const setSettings = useCallback((next: SettingsDto | null) => {
    settingsRef.current = next;
    setSettingsState(next);
  }, []);
  const [roster, setRoster] = useState<RosterDto | null>(null);
  const [prompts, setPrompts] = useState<PromptListDto | null>(null);
  const [failure, setFailure] = useState<string | null>(null);
  const [refusal, setRefusal] = useState<Refusal | null>(null);
  const [saved, setSaved] = useState<string | null>(null);
  const [writing, setWriting] = useState<string | null>(null);
  const [coordChanged, setCoordChanged] = useState(false);
  const [coordRunning, setCoordRunning] = useState(false);
  const running = useRef(false);
  const tail = useRef<Promise<unknown>>(Promise.resolve());
  const pending = useRef(0);
  // Counts the writes started: a read sent before one and answered after it is old.
  const epoch = useRef(0);
  // Whether the last write failed on the wire: its outcome is unknown, not refused.
  const unknown = useRef(false);
  const alive = useRef(true);
  // Writes a stale password refused: sent once after the login, dropped if the prompt is dismissed.
  const held = useRef(new Map<string, { value: SettingValue; forRepo: boolean; extra?: WriteExtra }>());
  const savedTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  // Whether the shell hands in its board (a coordinator's running is read from it).
  const shared = useRef(board !== undefined);
  shared.current = board !== undefined;

  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
      if (savedTimer.current !== null) {
        clearTimeout(savedTimer.current);
      }
    };
  }, []);

  const say = useCallback((text: string) => {
    setSaved(text);
    if (savedTimer.current !== null) {
      clearTimeout(savedTimer.current);
    }
    savedTimer.current = setTimeout(() => {
      if (alive.current) {
        setSaved(null);
      }
    }, SAVED_MS);
  }, []);

  // The three reads are independent on purpose: the roster asks each program
  // for its models and can take seconds, and the settings must not wait for it.
  const refresh = useCallback(async () => {
    const sent = epoch.current;
    const reads = [
      client.settings().then((next) => {
        if (!alive.current) {
          return;
        }
        // A read that raced a write and finished after it carries the old words;
        // while a write is queued the write's own answer is the newer one.
        if (pending.current === 0 && epoch.current === sent) {
          setSettings(next);
        }
        setFailure(null);
      }).catch((error: unknown) => {
        if (alive.current) {
          setFailure(reason(error));
        }
      }),
      rosterOnce(client).then((next) => {
        if (alive.current) {
          setRoster(next);
        }
      }).catch(() => {
        // Without the roster the pickers offer nothing; the settings still show.
      }),
      client.prompts().then((next) => {
        if (alive.current) {
          setPrompts(next);
        }
      }).catch(() => {
        // The Prompts page says it is still reading.
      }),
      // The shell's board says whether a coordinator runs; a dialog opened with
      // none (a test, a page with no board yet) reads it once.
      shared.current
        ? Promise.resolve()
        : client.state().then((next) => {
            if (alive.current) {
              running.current = coordinatorRunning(next);
              setCoordRunning(running.current);
            }
          }).catch(() => {
            // Not knowing whether a coordinator runs leaves the notice off.
          }),
    ];
    await Promise.all(reads);
  }, [client, setSettings]);

  useEffect(() => {
    if (board === undefined) {
      return;
    }
    running.current = coordinatorRunning(board ?? null);
    setCoordRunning(running.current);
  }, [board]);

  useEffect(() => {
    void refresh();
    const timer = setInterval(() => {
      if (pending.current === 0 && !hidden()) {
        void refresh();
      }
    }, POLL_MS);
    return () => clearInterval(timer);
  }, [refresh]);

  const write = useCallback(
    (key: string, value: SettingValue, forRepo: boolean, undo = false, extra?: WriteExtra): Promise<boolean> => {
      pending.current += 1;
      epoch.current += 1;
      const run = async (): Promise<boolean> => {
        if (alive.current) {
          setWriting(key);
          // An undo runs behind the refusal that caused it and must not wipe it.
          if (!undo) {
            setRefusal(null);
          }
          setSaved(null);
        }
        try {
          const body: SettingsPutDto = { key };
          if (value !== null) {
            body.value = value;
          }
          if (forRepo) {
            body.for_repo = true;
          }
          if (extra?.also && extra.also.length > 0) {
            body.also = extra.also.map((more) =>
              more.value === null ? { key: more.key } : { key: more.key, value: more.value },
            );
          }
          const reply = await client.putSetting(body);
          if (alive.current) {
            setSettings(reply.settings);
            say(outcomeOf(reply.outcome));
            if (needsCoordinatorRestart(key) && running.current) {
              setCoordChanged(true);
            }
          }
          return true;
        } catch (error) {
          unknown.current = error instanceof ApiError && error.code === "network";
          if (!undo && error instanceof ApiError && error.code === "reauth") {
            held.current.set(key, { value, forRepo, extra });
          }
          if (alive.current) {
            if (!undo) {
              setRefusal({ key, text: extra?.after ? `${reason(error)} ${extra.after}` : reason(error) });
            } else {
              // Putting a write back was refused too: say so, so the person knows the
              // role is still half switched and which key to look at.
              setRefusal((was) => ({
                key: was?.key ?? key,
                text: `${was?.text ?? ""} (and putting ${key} back was refused too: ${reason(error)}; it still holds the new value)`.trim(),
              }));
            }
          }
          return false;
        } finally {
          pending.current -= 1;
          epoch.current += 1;
          if (alive.current && pending.current === 0) {
            setWriting(null);
          }
        }
      };
      const next = tail.current.then(run, run);
      tail.current = next;
      return next;
    },
    [client, say, setSettings],
  );

  // The login that follows a refusal for a stale password sends what it refused.
  useEffect(() => {
    const offIn = client.onLoggedIn(() => {
      const sends = [...held.current];
      held.current.clear();
      for (const [key, next] of sends) {
        void write(key, next.value, next.forRepo, false, next.extra);
      }
    });
    const offOut = client.onReauthDismissed(() => held.current.clear());
    return () => {
      offIn();
      offOut();
    };
  }, [client, write]);

  const writeAll = useCallback(
    async (writes: Write[], forRepo: boolean, pick?: { label: string; role: string }): Promise<boolean> => {
      type Prior = string | boolean | string[] | null;
      const done: Array<{ key: string; prior: Prior; also: Array<{ key: string; prior: Prior }> }> = [];
      let current = settingsRef.current;
      // A program switch is ONE write of the program and its values: the service judges
      // them together, since each alone does not fit the other.
      for (const next of foldSwitch(writes)) {
        const prior = priorInScope(current, next.key, forRepo);
        const also = (next.also ?? []).map((more) => ({ key: more.key, prior: priorInScope(current, more.key, forRepo) }));
        const agent = [next, ...(next.also ?? [])].find((entry) => entry.key.endsWith(".agent"));
        const extra: WriteExtra | undefined =
          next.also && next.also.length > 0
            ? {
                also: next.also.map((more) => ({ key: more.key, value: more.value as SettingValue })),
                after: switchRefusal(agent?.key ?? next.key),
              }
            : undefined;
        if (!(await write(next.key, next.value as SettingValue, forRepo, false, extra))) {
          // A later write of the choice was refused: put back what it already wrote,
          // newest first, so the role is not left half switched. A write that never
          // got an answer may have landed: re-read instead of guessing it back.
          if (unknown.current) {
            void refresh();
            return false;
          }
          for (const undo of done.reverse()) {
            // Putting a switch back is one write too, the program first.
            const group = [{ key: undo.key, prior: undo.prior }, ...undo.also];
            group.sort((a, b) => Number(b.key.endsWith(".agent")) - Number(a.key.endsWith(".agent")));
            const [head, ...tail] = group;
            await write(
              head!.key,
              head!.prior as SettingValue,
              forRepo,
              true,
              tail.length > 0
                ? { also: tail.map((more) => ({ key: more.key, value: more.prior as SettingValue })) }
                : undefined,
            );
          }
          if (pick && /^roles\.[^.]+\.(agent|model|agents)$/.test(next.key)) {
            setRefusal((was) => (was === null ? was : { ...was, text: pickRefusal(was.text, pick.label, pick.role) }));
          }
          return false;
        }
        done.push({ key: next.key, prior, also });
        current = settingsRef.current;
      }
      return true;
    },
    [write, refresh],
  );

  const reloadRoster = useCallback(async () => {
    try {
      const read = client.roster();
      rosters.set(client, read);
      const next = await read;
      if (alive.current) {
        setRoster(next);
      }
    } catch {
      // The roster on screen stays; a failed read is tried again at the next open.
      rosters.delete(client);
    }
  }, [client]);

  const reloadPrompts = useCallback(async () => {
    try {
      const list = await client.prompts();
      if (alive.current) {
        setPrompts(list);
      }
    } catch {
      // The list is re-read on the next poll; a failed reload keeps what is shown.
    }
  }, [client]);

  return {
    settings,
    roster,
    prompts,
    failure,
    refusal,
    saved,
    writing,
    write,
    writeAll,
    restartNotice: restartNotice({ changed: coordChanged, running: coordRunning }),
    coordinatorRunning: coordRunning,
    reloadPrompts,
    reloadRoster,
    setPrompts,
    refuse: (key, error) => setRefusal({ key, text: reason(error) }),
    restartCoordinator: async () => {
      try {
        await client.restartCoordinator();
        setCoordChanged(false);
        return null;
      } catch (error) {
        return reason(error);
      }
    },
    say,
    clearNotices: () => {
      setRefusal(null);
      setSaved(null);
    },
  };
}
