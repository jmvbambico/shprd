// A refused answer (already answered, expired) shows the service's words and
// reads the asks again, so the dead card goes away.

// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { refusal, scripted } from "../settings/testkit";
import { AskCard } from "./AskCard";
import type { Card } from "./asks";

afterEach(cleanup);

const card: Card = {
  id: "A1",
  key: "A1",
  notice: false,
  buttons: [],
  from: "ask",
  task: "T1",
  ask: "A1",
  kind: "question",
  title: "Question",
  text: "Which branch?",
  options: [{ label: "main", answer: "main" }],
  freeText: false,
  verb: null,
  default_action: null,
  at: 1000,
  expires: null,
  seq: null,
};

describe("AskCard refusal", () => {
  it("shows the refusal and re-reads the asks", async () => {
    const { api } = scripted({ "POST /api/asks/answer": refusal(409, "conflict", "already answered") });
    const onAnswered = vi.fn(async () => undefined);
    render(<AskCard client={api} card={card} onAnswered={onAnswered} />);
    fireEvent.click(screen.getByRole("button", { name: "main" }));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("already answered"));
    expect(onAnswered).toHaveBeenCalledTimes(1);
  });

  it("keeps the refusal when the re-read fails too", async () => {
    const { api } = scripted({ "POST /api/asks/answer": refusal(409, "conflict", "expired") });
    const onAnswered = vi.fn(async () => {
      throw new Error("read failed");
    });
    render(<AskCard client={api} card={card} onAnswered={onAnswered} />);
    fireEvent.click(screen.getByRole("button", { name: "main" }));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("expired"));
    expect(onAnswered).toHaveBeenCalledTimes(1);
  });
});
