// The release flow shprd read from the repository's own docs when the space was
// made, offered for one click. The engine reads the docs; nobody types a setting.

import { useState } from "react";

import type { ApiClient } from "../api/client";
import type { ReleaseFlowDto } from "../gen";
import { reason } from "./useBoard";

/** The words the card shows for what was detected: one phrase a part. */
export function flowParts(flow: ReleaseFlowDto): string[] {
  const parts: string[] = [];
  if (flow.target) {
    parts.push(`Work lands on ${flow.target}`);
  }
  if (flow.sync) {
    parts.push(flow.sync === "none" ? "No automatic sync" : `Sync by ${flow.sync}`);
  }
  if (flow.checks.length > 0) {
    parts.push(`Checks: ${flow.checks.join(", ")}`);
  }
  return parts;
}

/** The card: what the docs say, with Confirm and Dismiss. */
export function ReleaseFlowCard({
  client,
  flow,
  onAnswered,
}: {
  client: ApiClient;
  flow: ReleaseFlowDto;
  onAnswered: () => Promise<void>;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function answer(choice: "confirm" | "dismiss") {
    setBusy(true);
    setError(null);
    try {
      await client.answerReleaseFlow(choice, { inlineReauth: true });
      await onAnswered();
    } catch (failure) {
      setError(reason(failure));
    }
    setBusy(false);
  }

  return (
    <section className="release-flow" aria-label="Release flow found">
      <p className="release-flow-lead">
        {flow.source ? `${flow.source} describes how this repository releases:` : "This repository describes how it releases:"}
      </p>
      <ul className="release-flow-parts">
        {flowParts(flow).map((part) => (
          <li key={part}>{part}</li>
        ))}
      </ul>
      {error !== null ? (
        <p className="tasks-wrong" role="alert">
          {error}
        </p>
      ) : null}
      <div className="release-flow-foot">
        <button type="button" className="plain-button" disabled={busy} onClick={() => void answer("dismiss")}>
          Keep my settings
        </button>
        <button type="button" className="primary-button" disabled={busy} onClick={() => void answer("confirm")}>
          {busy ? "Saving…" : "Use this"}
        </button>
      </div>
    </section>
  );
}
