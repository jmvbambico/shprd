//! `shprd agent answer`: the coordinator's reply to a worker's question.
//!
//! A worker's question or plan goes to the run's coordinator, not to the
//! person: no needs-you card shows for it. The coordinator answers it here, and
//! the answer reaches the waiting worker through the same queue file its own
//! `ask hook` or `ask raise` is polling, and is recorded in the log (so the
//! boards show it on the task). A question that is the person's decision
//! (product direction, money, credentials, anything irreversible) is passed on
//! with `--escalate`: only then does a card appear, and the person's answer
//! reaches the worker as it always did.

use anyhow::anyhow;
use shprd_core::ask::AskQueue;
use shprd_core::event::{Actor, EventKind};
use shprd_core::log::{Clock, SystemClock};

use crate::cli::AnswerArgs;
use crate::cmd::emit;
use crate::ctx::{CliError, Ctx};

/// Runs `agent answer`.
pub fn answer_verb(ctx: &Ctx, args: &AnswerArgs) -> Result<(), CliError> {
    if !matches!(ctx.actor, Actor::Orchestrator | Actor::Human) {
        return Err(CliError::Invalid(anyhow!(
            "only the coordinator answers a worker's question: a worker asks and waits"
        )));
    }
    let state = ctx.state()?;
    let now_ms = SystemClock.now_ms();
    let ask = match &args.ask {
        Some(id) => id.clone(),
        None => {
            let mut waiting: Vec<_> = state
                .asks
                .values()
                .filter(|ask| ask.task == args.task && ask.is_open_at(now_ms))
                .filter(|ask| state.awaits_coordinator(&ask.task, &ask.id))
                .collect();
            waiting.sort_by_key(|ask| ask.raised_seq);
            waiting.first().map(|ask| ask.id.clone()).ok_or_else(|| {
                CliError::Invalid(anyhow!(
                    "{} has no question waiting on you: `shprd brief` lists what workers asked",
                    args.task
                ))
            })?
        }
    };
    if args.escalate {
        let event = ctx.commit(EventKind::AskEscalated {
            task: args.task.clone(),
            ask,
        })?;
        return emit(ctx, &event);
    }
    let text = args.text.as_deref().unwrap_or_default().trim().to_string();
    if text.is_empty() {
        return Err(CliError::Invalid(anyhow!(
            "say the answer: `shprd agent answer --task {} \"<answer>\"`, or pass the question \
             to the person with `--escalate`",
            args.task
        )));
    }
    let kind = EventKind::AskAnswered {
        task: args.task.clone(),
        ask: ask.clone(),
        answer: text.clone(),
    };
    // The rules are asked before the worker's file is written, so an answer they
    // would refuse never reaches the worker.
    ctx.check(&kind)?;
    let queue = AskQueue::for_repo(&ctx.root);
    queue
        .answer(&args.task, &ask, &text, now_ms)
        .map_err(|err| CliError::Invalid(anyhow!(err)))?;
    match ctx.commit(kind) {
        Ok(event) => emit(ctx, &event),
        Err(err) => {
            // Not recorded, so not delivered: the question stays open.
            if let Ok(path) = queue.answer_path(&args.task, &ask) {
                let _ = std::fs::remove_file(path);
            }
            Err(err)
        }
    }
}
