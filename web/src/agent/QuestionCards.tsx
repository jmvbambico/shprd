// The cards for the dialog an agent's terminal waits on: one per question, each
// with its header, the question, every option with what it means (and its
// preview), a box for the person's own words, and one Send for all of them.
// Shared by the web and the phone chat, which are the same page.

import { useState } from "react";

import type { ChatAnswerItemDto, ChatQuestionDto } from "../gen";

/** What the person has answered so far to one question. */
interface Pick {
  /** The options chosen, counted from 1. */
  options: number[];
  /** The words typed as the dialog's own "Other". */
  text: string;
}

/**
 * The body `POST /api/chat/answer` takes for what has been picked, and the
 * questions (0-based) that still have no answer.
 *
 * A pick-one question answers with its words when it has any (pressing an option
 * clears them, so the two never meet), else with its pick; a pick-several one
 * sends its ticks and its words both.
 */
export function dialogAnswers(
  dialog: ChatQuestionDto,
  picks: readonly Pick[],
): { answers: ChatAnswerItemDto[]; missing: number[] } {
  const answers: ChatAnswerItemDto[] = [];
  const missing: number[] = [];
  dialog.questions.forEach((question, index) => {
    const pick = picks[index] ?? { options: [], text: "" };
    const text = pick.text.trim();
    const options = [...new Set(pick.options)].sort((a, b) => a - b);
    if (question.multi_select) {
      if (options.length === 0 && text === "") {
        missing.push(index);
      }
      answers.push(text === "" ? { options } : { options, text });
    } else if (text !== "") {
      answers.push({ options: [], text });
    } else if (options.length > 0) {
      answers.push({ options: [options[options.length - 1] as number] });
    } else {
      missing.push(index);
      answers.push({ options: [] });
    }
  });
  return { answers, missing };
}

interface QuestionCardsProps {
  dialog: ChatQuestionDto;
  /** The dialog was just answered: the cards wait, disabled, for the record to catch up. */
  sent: boolean;
  /** Why the last answer did not go through; the cards stay as they are. */
  failure: string | null;
  onSend: (answers: ChatAnswerItemDto[]) => void;
}

/** Every question of the waiting dialog as a card, answered in any order and sent together. */
export function QuestionCards({ dialog, sent, failure, onSend }: QuestionCardsProps) {
  const [picks, setPicks] = useState<Pick[]>(() => dialog.questions.map(() => ({ options: [], text: "" })));
  const [hint, setHint] = useState(false);
  const lone = dialog.questions.length === 1 && !dialog.questions[0]?.multi_select;
  const { answers, missing } = dialogAnswers(dialog, picks);
  const total = dialog.questions.length;

  function update(index: number, next: Pick) {
    setHint(false);
    setPicks((held) => held.map((pick, at) => (at === index ? next : pick)));
  }

  function choose(index: number, option: number, multi: boolean) {
    const held = picks[index] ?? { options: [], text: "" };
    if (multi) {
      const options = held.options.includes(option)
        ? held.options.filter((n) => n !== option)
        : [...held.options, option];
      update(index, { ...held, options });
      return;
    }
    update(index, { options: [option], text: "" });
    // A dialog of one pick-one question is answered by the press itself.
    if (lone) {
      onSend([{ options: [option] }]);
    }
  }

  function send() {
    if (missing.length > 0) {
      setHint(true);
      return;
    }
    onSend(answers);
  }

  return (
    <div className="question-cards" data-testid="chat-question">
      {dialog.questions.map((question, index) => {
        const pick = picks[index] ?? { options: [], text: "" };
        const name = `question-${dialog.id}-${index}`;
        return (
          <section key={name} className="question-card" aria-label={question.header !== "" ? question.header : `Question ${index + 1}`}>
            <p className="question-card-head">
              <strong>{question.header !== "" ? question.header : "Question"}</strong>
              {total > 1 ? <span className="dim"> · {index + 1} of {total}</span> : null}
              {question.multi_select ? <span className="dim"> · pick several</span> : null}
            </p>
            <p className="question-card-text">{question.question}</p>
            <div className="question-card-options" role={question.multi_select ? "group" : "radiogroup"}>
              {question.options.map((option, at) => {
                const number = at + 1;
                return (
                  <label key={option.label} className="question-option" data-on={pick.options.includes(number)}>
                    <input
                      type={question.multi_select ? "checkbox" : "radio"}
                      name={name}
                      checked={pick.options.includes(number)}
                      disabled={sent}
                      onChange={() => choose(index, number, question.multi_select)}
                    />
                    <span className="question-option-body">
                      <span className="question-option-label">{option.label}</span>
                      {option.description !== "" ? <span className="dim">{option.description}</span> : null}
                      {option.preview !== "" ? <pre className="question-option-preview">{option.preview}</pre> : null}
                    </span>
                  </label>
                );
              })}
            </div>
            <input
              type="text"
              className="question-other"
              aria-label={`Your own answer${total > 1 ? ` to question ${index + 1}` : ""}`}
              placeholder="Or type your own answer"
              value={pick.text}
              disabled={sent}
              onChange={(event) =>
                update(index, {
                  options: question.multi_select ? pick.options : [],
                  text: event.target.value,
                })
              }
            />
          </section>
        );
      })}
      <div className="question-send">
        <button type="button" className="primary-button" disabled={sent} onClick={send}>
          {total > 1 ? `Send answers (${total - missing.length} of ${total})` : "Send answer"}
        </button>
        {sent ? <span className="dim">Sent, waiting for the agent.</span> : null}
        {hint && missing.length > 0 ? (
          <span className="dim">Answer {missing.map((at) => `question ${at + 1}`).join(", ")} first.</span>
        ) : null}
        {failure !== null ? (
          <span className="chat-said" role="alert" data-kind="problem">
            {failure}
          </span>
        ) : null}
      </div>
    </div>
  );
}
