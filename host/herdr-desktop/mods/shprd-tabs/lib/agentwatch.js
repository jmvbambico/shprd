// Following Herdr's own agent state instead of polling for it.
//
// Herdr 0.1.19 keeps `agents()` live: a mod that reads it while it renders is
// drawn again when an agent's status changes, and each `AgentInfo` carries
// `status`, `since` (when that state last changed) and `seq`. So a view can ask
// "did Herdr's agents move?" by comparing a signature of them at render time,
// and read its own data once when they did, rather than on a timer.
//
// Shared: the source is `mods/lib/agentwatch.js`; `bin/sync-shared` copies it
// into every mod folder that uses it. Edit the source, never a copy.

/** One word for the agents' state: address, status, since and seq of each. */
export function agentSignature(list) {
  if (!Array.isArray(list)) return "";
  return list.map((agent) => `${agent.address}:${agent.status}:${agent.since ?? ""}:${agent.seq ?? ""}:${agent.pinned ? 1 : 0}`).join("|");
}

/**
 * Notes the agents `owner` just saw and answers whether they moved since the last
 * note. The first note is a baseline (the caller has just read what it shows), so
 * it answers false.
 */
export function agentsMoved(owner, list) {
  const next = agentSignature(list);
  const before = owner.__agentSig;
  owner.__agentSig = next;
  return before !== undefined && before !== next;
}
