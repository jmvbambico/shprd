// A small password field for a write the service refused for a stale session.
//
// A chat line or a new task is not worth a full-page login: the field sits
// beside the composer or the add form, and the caller sends the held write once
// `onAccepted` fires. Cancel drops it.

import { useState, type FormEvent } from "react";

import { ApiError, type ApiClient } from "../api/client";

/** The inline password field. */
export function InlinePassword({
  client,
  onAccepted,
  onCancel,
}: {
  client: ApiClient;
  /** The password was accepted; send what was held. */
  onAccepted: () => void;
  /** The person dismissed the field; drop what was held. */
  onCancel: () => void;
}) {
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function submit(event: FormEvent) {
    event.preventDefault();
    event.stopPropagation();
    if (busy || password === "") {
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await client.login(password, false);
    } catch (failure) {
      setBusy(false);
      setError(failure instanceof ApiError ? failure.message : "the service did not answer");
      return;
    }
    setBusy(false);
    setPassword("");
    onAccepted();
  }

  return (
    <form className="accept-password inline-password" aria-label="Enter your password again" onSubmit={(event) => void submit(event)}>
      <input
        className="input"
        type="password"
        aria-label="Your password"
        placeholder="Your password, to send this"
        autoComplete="current-password"
        autoFocus
        value={password}
        onChange={(event) => setPassword(event.target.value)}
      />
      <button type="submit" className="primary-button" disabled={busy || password === ""}>
        Continue
      </button>
      <button type="button" className="plain-button" onClick={onCancel}>
        Cancel
      </button>
      {error !== null ? (
        <span className="accept-error" role="alert">
          {error}
        </span>
      ) : null}
    </form>
  );
}
