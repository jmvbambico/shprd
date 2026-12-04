// A refused answer (already answered, expired) shows the service's words and
// reads the asks again, so the dead card goes away.

// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { json, refusal, scripted } from "../settings/testkit";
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

  it("sends the answer again after the password dialog accepts a password", async () => {
    let tries = 0;
    const { api } = scripted({
      "POST /api/asks/answer": () => (++tries === 1 ? refusal(401, "reauth", "enter your password again") : json(200, { ok: true })),
      "POST /api/login": json(200, { ok: true }),
    });
    const onAnswered = vi.fn(async () => undefined);
    render(<AskCard client={api} card={card} onAnswered={onAnswered} />);
    fireEvent.click(screen.getByRole("button", { name: "main" }));
    await waitFor(() => expect(tries).toBe(1));
    await api.login("pw", false);
    await waitFor(() => expect(tries).toBe(2));
    await waitFor(() => expect(onAnswered).toHaveBeenCalledTimes(1));
  });

  it("drops the answer when the password prompt is dismissed, so a later login sends nothing", async () => {
    let tries = 0;
    const { api } = scripted({
      "POST /api/asks/answer": () => (++tries === 1 ? refusal(401, "reauth", "enter your password again") : json(200, { ok: true })),
      "POST /api/login": json(200, { ok: true }),
    });
    const onAnswered = vi.fn(async () => undefined);
    render(<AskCard client={api} card={card} onAnswered={onAnswered} />);
    fireEvent.click(screen.getByRole("button", { name: "main" }));
    await waitFor(() => expect(tries).toBe(1));
    api.dismissReauth();
    await api.login("pw", false);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(tries).toBe(1);
    expect(onAnswered).not.toHaveBeenCalled();
  });
});

describe("AskCard buttons", () => {
  const need: Card = {
    ...card,
    id: "need:7",
    from: "escalation",
    ask: null,
    options: [],
    seq: 7,
    buttons: [{ id: "review", label: "Review", payload: null, confirm: false, local: "review" }],
  };

  it("draws Review as the way into the Accept card and posts nothing (ND4)", () => {
    const { api, calls } = scripted({});
    const onReview = vi.fn();
    render(<AskCard client={api} card={need} onAnswered={async () => undefined} onReview={onReview} />);
    fireEvent.click(screen.getByRole("button", { name: "Review" }));
    expect(onReview).toHaveBeenCalledWith("T1");
    expect(screen.queryByRole("button", { name: "Dismiss" })).toBeNull();
    expect(calls).toHaveLength(0);
  });

  it("holds a refused card action and sends it after the login; a dismissed prompt drops it (SHP-232)", async () => {
    let tries = 0;
    const { api } = scripted({
      "POST /api/action": () => (++tries === 1 ? refusal(401, "reauth", "enter your password again") : json(200, { ok: true })),
      "POST /api/login": json(200, { ok: true }),
    });
    const resend: Card = {
      ...need,
      buttons: [
        { id: "resend", label: "Resend brief", payload: { kind: "task.resend_brief", task: "T1" }, confirm: false, local: null },
      ],
    };
    const onAnswered = vi.fn(async () => undefined);
    render(<AskCard client={api} card={resend} onAnswered={onAnswered} />);
    fireEvent.click(screen.getByRole("button", { name: "Resend brief" }));
    await waitFor(() => expect(tries).toBe(1));
    await api.login("pw", false);
    await waitFor(() => expect(tries).toBe(2));
    await waitFor(() => expect(onAnswered).toHaveBeenCalledTimes(1));

    tries = 0;
    fireEvent.click(screen.getByRole("button", { name: "Resend brief" }));
    await waitFor(() => expect(tries).toBe(1));
    api.dismissReauth();
    await api.login("pw", false);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(tries).toBe(1);
  });

  it("reads again after a refused card action (ND10)", async () => {
    const { api } = scripted({ "POST /api/action": refusal(409, "conflict", "already decided") });
    const onAnswered = vi.fn(async () => undefined);
    const withDrop: Card = { ...need, buttons: [{ id: "dismiss", label: "Dismiss", payload: { kind: "need.dismiss", seq: 7 }, confirm: false }] };
    render(<AskCard client={api} card={withDrop} onAnswered={onAnswered} />);
    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("already decided"));
    expect(onAnswered).toHaveBeenCalledTimes(1);
  });

  it("reads again once when an ask runs out (ND10)", async () => {
    const { api } = scripted({});
    const onAnswered = vi.fn(async () => undefined);
    render(<AskCard client={api} card={{ ...card, expires: Date.now() - 1 }} onAnswered={onAnswered} />);
    await waitFor(() => expect(onAnswered).toHaveBeenCalledTimes(1));
  });

});

describe("AskCard page-side buttons", () => {
  const withButtons: Card = {
    ...card,
    from: "escalation",
    ask: null,
    options: [],
    buttons: [
      { id: "review", label: "Review", payload: null, confirm: false, local: "review" },
      { id: "reply", label: "Reply", payload: null, confirm: false, local: "reply" },
    ],
  };

  it("draws Review and Reply, and runs the page's own move", () => {
    const { api } = scripted({});
    const onReview = vi.fn();
    const onReply = vi.fn();
    render(<AskCard client={api} card={withButtons} onAnswered={async () => undefined} onReview={onReview} onReply={onReply} />);
    fireEvent.click(screen.getByRole("button", { name: "Review" }));
    expect(onReview).toHaveBeenCalledWith("T1");
    fireEvent.click(screen.getByRole("button", { name: "Reply" }));
    expect(onReply).toHaveBeenCalledTimes(1);
  });

  it("draws no Review where the page cannot open Accept", () => {
    const { api } = scripted({});
    render(<AskCard client={api} card={withButtons} onAnswered={async () => undefined} />);
    expect(screen.queryByRole("button", { name: "Review" })).toBeNull();
  });
});
