//! `shprd ask hook` and `shprd ask raise`: how a card reaches the person.
//!
//! A Claude Code or Codex `PermissionRequest` hook hands the program's payload
//! on stdin to [`hook`]; this verb turns it into an
//! [`Ask`](shprd_core::ask::Ask) in the run's queue, records it in the ledger,
//! and waits for the person's answer. The answer is printed in the shape the
//! program's hook expects, and only then does the agent carry on.
//!
//! A program whose CLI has no ask hook cannot reach a card at all, so its
//! worker raises one itself with [`raise`]: the same queue file, the same
//! ledger event and the same wait, and the answer is printed in the person's own
//! words. The worker's brief picks between the two from the program's harness
//! (`[asks] supported`), never from a list of program names.
//!
//! Neither verb decides by itself: a timeout, a payload it cannot read or a
//! task the run does not know leaves the program's own prompt in place, so the
//! person can still answer there.
//!
//! The flow follows Shepherdr's ask hook (MIT, `mods/chat/ask-hook.sh`,
//! `service/asks.ts`, tag `v3.1.34`, commit `a3f327a`): the hook waits, the
//! person answers, and no hook invents a decision.

use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::anyhow;
use serde_json::{Map, Value, json};
use shprd_agents::asks::{AskHookInstall, AskHookInstaller, AskHookPaths};
use shprd_agents::data::DataDir;
use shprd_agents::harness::Harness;
use shprd_core::ask::{Ask, AskAnswer, AskError, AskKind, AskQueue};
use shprd_core::event::{Actor, EventKind};
use shprd_core::log::{Clock, SystemClock};
use shprd_core::rules::RuleError;

use crate::cli::{AskHookArgs, AskInstallArgs, AskKindArg, AskListArgs, AskRaiseArgs, AskShowArgs};
use crate::ctx::{CliError, Ctx, resolve_checkout, resolve_root};

/// The environment variable a worker's launch sets with its task id.
const TASK_ENV: &str = "SHPRD_TASK";

/// How long a hook waits when nothing says otherwise, seconds.
const DEFAULT_TIMEOUT_SECS: u64 = 1800;

/// How often a waiting hook looks for an answer.
const POLL: Duration = Duration::from_millis(100);

/// A counter that keeps two asks made in the same millisecond apart.
static NEXT: AtomicU64 = AtomicU64::new(0);

/// The parts of a program's hook payload shprd reads.
#[derive(Debug, Default)]
struct Payload {
    /// The tool the agent called, e.g. `Bash` or `AskUserQuestion`.
    tool: String,
    /// The tool's input, kept whole so a question's answer can be put back.
    input: Value,
    /// The whole payload as text, so Claude Code's own warning wording is found
    /// wherever the program put it.
    raw: String,
}

impl Payload {
    /// Reads a hook payload, or nothing when stdin is not one.
    fn read() -> Self {
        let mut raw = String::new();
        if std::io::stdin().read_to_string(&mut raw).is_err() {
            return Self::default();
        }
        let Ok(value) = serde_json::from_str::<Value>(&raw) else {
            return Self::default();
        };
        Self {
            tool: value
                .get("tool_name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            input: value.get("tool_input").cloned().unwrap_or(Value::Null),
            raw,
        }
    }
}

/// One ask as the hook made it, with what the program needs to print its
/// answer afterwards.
#[derive(Debug)]
struct Words {
    kind: AskKind,
    text: String,
    options: Vec<String>,
    /// The first question's own words, which Claude's `updatedInput` keys its
    /// answers by.
    question: Option<String>,
}

/// Turns a hook payload into the ask a card shows.
fn words(payload: &Payload) -> Option<Words> {
    let input = payload.input.as_object();
    match payload.tool.as_str() {
        "AskUserQuestion" => {
            let questions = input
                .and_then(|input| input.get("questions"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let first = questions.first()?;
            let text = first
                .get("question")
                .and_then(Value::as_str)
                .unwrap_or("A question")
                .to_string();
            let options = first
                .get("options")
                .and_then(Value::as_array)
                .map(|options| {
                    options
                        .iter()
                        .filter_map(|option| {
                            option
                                .get("label")
                                .and_then(Value::as_str)
                                .or_else(|| option.as_str())
                                .map(strip_recommended)
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(Words {
                kind: AskKind::Question,
                question: Some(text.clone()),
                text,
                options,
            })
        }
        "ExitPlanMode" => {
            let plan = input
                .and_then(|input| input.get("plan"))
                .and_then(Value::as_str)
                .unwrap_or("A plan to approve")
                .to_string();
            Some(Words {
                kind: AskKind::Plan,
                text: plan,
                options: vec!["Approve".to_string(), "Reject".to_string()],
                question: None,
            })
        }
        _ => {
            let text = input
                .and_then(|input| {
                    input
                        .get("description")
                        .and_then(Value::as_str)
                        .or_else(|| input.get("command").and_then(Value::as_str))
                        .or_else(|| input.get("file_path").and_then(Value::as_str))
                })
                .map(str::to_string)
                .or_else(|| (!payload.tool.is_empty()).then(|| format!("Use {}", payload.tool)))?;
            Some(Words {
                kind: AskKind::Permission,
                text,
                options: vec!["Allow".to_string(), "Deny".to_string()],
                question: None,
            })
        }
    }
}

/// The choices a raised card offers: the caller's own, else a yes or a no.
///
/// A permission or a plan is a yes or a no, and a card with no choices would
/// make the person type one. A plan is approved or rejected, a permission
/// allowed or denied.
fn raise_options(kind: AskKind, given: &[String]) -> Vec<String> {
    let words: [&str; 2] = match kind {
        _ if kind == AskKind::Question || !given.is_empty() => return given.to_vec(),
        AskKind::Plan => ["Approve", "Reject"],
        _ => ["Allow", "Deny"],
    };
    words.iter().map(|word| word.to_string()).collect()
}

/// A choice label without the "(Recommended)" tag Claude puts on one.
fn strip_recommended(label: &str) -> String {
    let trimmed = label.trim_end();
    let without = trimmed
        .strip_suffix("(Recommended)")
        .or_else(|| trimmed.strip_suffix("(recommended)"))
        .unwrap_or(trimmed);
    without.trim_end().to_string()
}

/// Runs `ask hook`.
pub fn hook(args: &AskHookArgs, repo: Option<&Path>) -> Result<(), CliError> {
    let Some(task) = args.task.clone().or_else(task_of_env) else {
        // Without a task there is nowhere to put the card; the program's own
        // prompt is the only way left to answer.
        return Ok(());
    };
    // The hook runs in a worker's worktree, and the queue it writes to is the
    // run's: `resolve_root` follows a linked worktree to the repository.
    let root = resolve_root(repo)?;
    let payload = Payload::read();
    // Claude Code's own check on an `rm` of a variable path would sit blocked
    // until it auto-declines; answer it now, with the rewrite.
    if args.kind.is_none()
        && let Some(refusal) = dangerous_rm_denial(&payload)
    {
        println!("{refusal}");
        return Ok(());
    }
    let made = match (&args.kind, &args.text) {
        // A test, or a program whose payload shprd cannot read, may spell the
        // ask out directly.
        (Some(kind), text) => {
            let kind = ask_kind(*kind);
            let text = text
                .clone()
                .unwrap_or_else(|| default_text(kind).to_string());
            Some(Words {
                kind,
                question: (kind == AskKind::Question).then(|| text.clone()),
                text,
                options: args.options.clone(),
            })
        }
        (None, _) => words(&payload),
    };
    let Some(made) = made else {
        return Ok(());
    };
    let timeout_secs = args
        .timeout_secs
        .or_else(|| harness_timeout(&args.program))
        .unwrap_or(DEFAULT_TIMEOUT_SECS);
    let id = args
        .id
        .clone()
        .unwrap_or_else(|| ask_id(SystemClock.now_ms()));
    let actor = Actor::Agent {
        id: args.program.clone(),
    };
    // Refused or unreadable: the hook says nothing and lets the program ask.
    if raise_card(&root, actor, &task, &made, &id, timeout_secs).is_err() {
        return Ok(());
    }
    let queue = AskQueue::for_repo(&root);
    // The watch pass closes the card when this process is gone.
    let _ = queue.set_owner(&task, &id, std::process::id());
    let Some(answer) = wait_for_answer(&queue, &task, &id, timeout_secs) else {
        return Ok(());
    };
    // The engine closed the card because its prompt is gone: that is no choice,
    // so the hook says nothing and lets the program ask.
    if answer.text == shprd_core::state::CLOSED_PROMPT_GONE {
        return Ok(());
    }
    let value = decision(
        made.kind,
        made.question.as_deref(),
        &payload.input,
        &answer.text,
    );
    let text = serde_json::to_string(&value)
        .map_err(|err| CliError::other(anyhow!(err).context("serializing the decision")))?;
    println!("{text}");
    Ok(())
}

/// Runs `ask raise`: the agent's own way to raise a needs-you card.
///
/// A program whose CLI has no ask hook cannot turn its own question into a
/// card, so its worker's brief tells it to run this instead. The card is raised
/// exactly as a hook raises it (same queue file, same ledger event, same
/// blocking wait); only the printed answer differs: this verb prints the
/// person's answer in their own words, because no program's hook shape is
/// waiting for it.
pub fn raise(args: &AskRaiseArgs, ctx: &Ctx) -> Result<(), CliError> {
    let task = match args.task.clone().or_else(task_of_env) {
        Some(task) => task,
        None => {
            // A coordinator has no task (`$SHPRD_TASK` is set only for a task),
            // so this points it at the run-wide verb rather than leaving it
            // with a refusal it cannot act on.
            return Err(CliError::other(anyhow!(
                "no task for this ask: run it in the task's worktree (where `$SHPRD_TASK` is set) \
                 or name one with `--task`; a run-wide question has no task, so raise it with \
                 `shprd agent escalate --body <question> --default <what happens if nobody answers>`"
            )));
        }
    };
    let text = args.text.trim().to_string();
    if text.is_empty() {
        return Err(CliError::other(anyhow!(
            "`--text` is empty: say what the person is asked, in one sentence"
        )));
    }
    let kind = ask_kind(args.kind);
    let options = raise_options(kind, &args.options);
    for option in &options {
        if let Some(why) = shprd_core::ask::option_refusal(option) {
            return Err(CliError::other(anyhow!(why)));
        }
    }
    let made = Words {
        kind,
        question: (kind == AskKind::Question).then(|| text.clone()),
        text,
        options,
    };
    let timeout_secs = args.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
    let id = args
        .id
        .clone()
        .unwrap_or_else(|| ask_id(SystemClock.now_ms()));
    raise_card(
        &ctx.root,
        ctx.actor.clone(),
        &task,
        &made,
        &id,
        timeout_secs,
    )?;
    let queue = AskQueue::for_repo(&ctx.root);
    // The sweep closes the card when this process is gone: a CLI's shell-tool
    // limit kills a long `ask raise`, and nobody would read the answer after.
    let _ = queue.set_owner(&task, &id, std::process::id());
    let Some(answer) = wait_for_answer(&queue, &task, &id, timeout_secs) else {
        return Err(CliError::other(anyhow!(
            "no answer within {timeout_secs}s: card {id:?} is still open, so raise it again if the \
             decision still blocks you, or hand in as blocked with the question in your summary"
        )));
    };
    if ctx.json {
        let ask = queue
            .read(&task, &id)
            .map_err(|err| CliError::other(anyhow!(err).context("reading the answered ask")))?;
        let text = serde_json::to_string_pretty(&ask)
            .map_err(|err| CliError::other(anyhow!(err).context("serializing the answered ask")))?;
        println!("{text}");
    } else {
        println!("{}", answer.text);
    }
    Ok(())
}

/// Runs `ask list`: the asks in the run's queue, one line each (or JSON).
///
/// Open asks by default; `--all` adds answered and expired ones. The full
/// question and options are in `ask show`, so nobody parses the event log.
pub fn list(args: &AskListArgs, ctx: &Ctx) -> Result<(), CliError> {
    let queue = AskQueue::for_repo(&ctx.root);
    let now = SystemClock.now_ms();
    let mut asks = queue
        .all()
        .map_err(|err| CliError::other(anyhow!(err).context("reading the ask queue")))?;
    // A scope card is moot now that declared paths are only a hint, so an open
    // one a log written before that still holds is not listed as open.
    asks.retain(|ask| {
        args.all || (ask.is_open_at(now) && !shprd_core::ask::is_scope_card(&ask.id))
    });
    if let Some(task) = &args.task {
        asks.retain(|ask| &ask.task == task);
    }
    if ctx.json {
        let text = serde_json::to_string_pretty(&asks)
            .map_err(|err| CliError::other(anyhow!(err).context("serializing the asks")))?;
        println!("{text}");
    } else if asks.is_empty() {
        println!("no asks");
    } else {
        for ask in &asks {
            println!("{}", list_line(ask, now));
        }
    }
    Ok(())
}

/// Runs `ask show`: one ask's full text and options.
pub fn show(args: &AskShowArgs, ctx: &Ctx) -> Result<(), CliError> {
    let queue = AskQueue::for_repo(&ctx.root);
    let found = find_ask(&queue, &args.id, args.task.as_deref())?;
    if ctx.json {
        let text = serde_json::to_string_pretty(&found)
            .map_err(|err| CliError::other(anyhow!(err).context("serializing the ask")))?;
        println!("{text}");
    } else {
        println!("{}", show_text(&found, SystemClock.now_ms()));
    }
    Ok(())
}

/// The one ask with this id, in `task` when named; an id in two tasks must be
/// told apart with `--task`.
fn find_ask(queue: &AskQueue, id: &str, task: Option<&str>) -> Result<Ask, CliError> {
    let mut hits: Vec<Ask> = queue
        .all()
        .map_err(|err| CliError::other(anyhow!(err).context("reading the ask queue")))?
        .into_iter()
        .filter(|ask| ask.id == id && task.is_none_or(|task| ask.task == task))
        .collect();
    match hits.len() {
        0 => Err(CliError::other(anyhow!(
            "no ask {id:?}{}: `shprd ask list --all` shows every ask",
            task.map(|task| format!(" on task {task:?}"))
                .unwrap_or_default()
        ))),
        1 => Ok(hits.remove(0)),
        _ => Err(CliError::other(anyhow!(
            "ask {id:?} exists on {} tasks: name one with `--task`",
            hits.len()
        ))),
    }
}

/// Where an ask stands at `now_ms`.
fn state_word(ask: &Ask, now_ms: u64) -> &'static str {
    if ask.answer.is_some() {
        "answered"
    } else if ask.is_open_at(now_ms) {
        "open"
    } else {
        "expired"
    }
}

/// One line of `ask list`.
fn list_line(ask: &Ask, now_ms: u64) -> String {
    let first = ask.text.lines().next().unwrap_or_default();
    format!(
        "{}\t{}\t{}\t{}\t{}",
        ask.task,
        ask.id,
        state_word(ask, now_ms),
        ask.kind.word(),
        first
    )
}

/// The full text of `ask show`: question, options and answer.
fn show_text(ask: &Ask, now_ms: u64) -> String {
    let mut out = format!(
        "ask {} on {} ({}, {})\n\n{}\n",
        ask.id,
        ask.task,
        ask.kind.word(),
        state_word(ask, now_ms),
        ask.text
    );
    if !ask.options.is_empty() {
        out.push_str("\noptions:\n");
        for (n, option) in ask.options.iter().enumerate() {
            out.push_str(&format!("  {}. {option}\n", n + 1));
        }
    }
    if let Some(answer) = &ask.answer {
        out.push_str(&format!("\nanswer: {}\n", answer.text));
    }
    out.trim_end().to_string()
}

/// The task a worker's verbs read from the environment, when one is set.
fn task_of_env() -> Option<String> {
    std::env::var(TASK_ENV)
        .ok()
        .filter(|value| !value.is_empty())
}

/// One kind arg as the ask's kind.
fn ask_kind(kind: AskKindArg) -> AskKind {
    match kind {
        AskKindArg::Question => AskKind::Question,
        AskKindArg::Permission => AskKind::Permission,
        AskKindArg::Plan => AskKind::Plan,
    }
}

/// Raises one card in the run's queue and ledger, or says why it could not.
///
/// Every caller that raises a card goes through here, so the hook and
/// `ask raise` cannot raise two different things. The raise is create-new: only
/// the process whose write lands first owns the ask. A process that loses the
/// race must not touch the queue file — deleting it would leave the ledger's
/// `ask_raised` with no file to answer and strand every waiting caller until
/// their timeouts — so it waits like the owner does and says nothing about it.
fn raise_card(
    root: &Path,
    actor: Actor,
    task: &str,
    made: &Words,
    id: &str,
    timeout_secs: u64,
) -> Result<(), CliError> {
    let now_ms = SystemClock.now_ms();
    let ask = Ask::new(
        id.to_string(),
        task.to_string(),
        made.kind,
        made.text.clone(),
        now_ms,
    )
    .with_options(made.options.clone())
    .expires_at(now_ms.saturating_add(timeout_secs.saturating_mul(1_000)));
    let ctx = Ctx::new(root.to_path_buf(), actor, false, true);
    let raised = EventKind::AskRaised {
        task: task.to_string(),
        ask: id.to_string(),
        ask_kind: made.kind,
        text: made.text.clone(),
        options: made.options.clone(),
        created_at_ms: now_ms,
        expires_at_ms: ask.expires_at_ms,
    };
    ctx.check(&raised)?;
    let queue = AskQueue::for_repo(&ctx.root);
    let raised_here = match queue.raise(&ask) {
        Ok(()) => true,
        Err(AskError::AlreadyRaised { .. }) => false,
        Err(err) => {
            return Err(CliError::other(anyhow!(err).context("writing the ask")));
        }
    };
    match ctx.commit(raised) {
        Ok(_) => Ok(()),
        // The log already holds this ask: another caller won the race, or a
        // crashed one left its file behind. Keep the queue file so the ask
        // stays answerable, and wait for the answer like its owner would.
        Err(CliError::Refused(RuleError::AskAlreadyRaised { .. })) => Ok(()),
        Err(err) => {
            // We made the file and the log refused the ask, so this process's
            // write is the one to undo; a file it did not make is left alone.
            if raised_here {
                let _ = queue.remove(task, id);
            }
            Err(err)
        }
    }
}

/// Waits for the answer to `task`'s ask `id`, or `None` when the wait runs out.
///
/// A broken answer file is not a decision, so it keeps the caller waiting
/// rather than answering on the program's behalf.
fn wait_for_answer(queue: &AskQueue, task: &str, id: &str, timeout_secs: u64) -> Option<AskAnswer> {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        // Still open, or a broken answer file: neither is a decision, so keep
        // waiting until the deadline.
        if let Ok(Some(answer)) = queue.answer_of(task, id) {
            return Some(answer);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(POLL);
    }
}

/// The ask timeout the program's own harness names, in seconds.
///
/// A run with no data directory, or a program shprd has no harness for, says
/// nothing, and the caller falls back to [`DEFAULT_TIMEOUT_SECS`].
fn harness_timeout(program: &str) -> Option<u64> {
    let data = crate::cmd::roster::resolve_data_dir();
    let harness = data.harness(program).ok()?;
    harness
        .asks()
        .timeout_seconds
        .map(u64::from)
        .filter(|secs| *secs > 0)
}

/// The program's harness, loaded and checked, naming where it was looked for.
fn load_harness(data: &DataDir, program: &str) -> Result<Harness, CliError> {
    let rel = format!("harness/{program}.toml");
    data.harness(program).map_err(|err| {
        CliError::other(anyhow!(err).context(format!(
            "no harness for {program:?} at {} (set SHPRD_DATA_DIR to a directory holding `harness/`)",
            data.path(&rel).display()
        )))
    })
}

/// Runs `ask install`: writes the program's ask hook into the task's worktree.
///
/// The config file is the program's own worktree-local one
/// (`.claude/settings.local.json`, `.codex/hooks.json`), never the person's
/// global config; the installer refuses a harness that names a `~/...` target.
pub fn install(args: &AskInstallArgs, repo: Option<&Path>) -> Result<(), CliError> {
    let data = crate::cmd::roster::resolve_data_dir();
    let harness = load_harness(&data, &args.program)?;
    // The installer writes into the checkout it is pointed at, so a worktree
    // stays a worktree here: only the run's log follows the repository.
    let worktree = match &args.worktree {
        Some(path) => path.clone(),
        None => resolve_checkout(repo)?,
    };
    let binary = std::env::current_exe()
        .map_err(|err| CliError::other(anyhow!(err).context("finding the shprd binary")))?;
    let hook = args
        .hook
        .clone()
        .unwrap_or_else(|| worktree.join(".shprd").join("ask-hook.sh"));
    let installer = harness.ask_installer();
    let paths = AskHookPaths::new(&hook, &worktree, &binary);
    let outcome = installer.install(&paths).map_err(|err| {
        CliError::other(anyhow!(err).context(format!(
            "installing the {} ask hook in {}",
            args.program,
            worktree.display()
        )))
    })?;
    let config = harness.spec().asks.config.as_deref().unwrap_or("-");
    let word = match outcome {
        AskHookInstall::Added => "installed",
        AskHookInstall::AlreadyThere => "already installed",
        AskHookInstall::Unsupported => "no hook to install",
    };
    println!("{}\t{word}\t{config}\t{}", args.program, hook.display());
    Ok(())
}

/// What a flag-only ask says when it names no text.
fn default_text(kind: AskKind) -> &'static str {
    match kind {
        AskKind::Question => "A question",
        AskKind::Permission => "Permission to run a tool",
        AskKind::Plan => "A plan to approve",
    }
}

/// Answers the waiting hook prints, in the shape Claude Code and Codex read.
///
/// Both programs take the same `hookSpecificOutput` envelope for a
/// `PermissionRequest`; a question's answer also goes back as the tool's input
/// with `answers`, and a plan or permission is an `allow` or a `deny`.
fn decision(kind: AskKind, question: Option<&str>, input: &Value, answer: &str) -> Value {
    // A permission or a plan is allowed only by an answer that says yes: free text
    // that says neither ("nah", "n", "wait", "hmm") is a refusal, never a grant
    // (S37). A question's free text is its answer, so only a refusal dismisses it.
    let denied = match kind {
        AskKind::Question => is_denial(answer),
        AskKind::Permission | AskKind::Plan => !is_approval(answer) || is_denial(answer),
    };
    if denied {
        let message = match kind {
            AskKind::Plan => "The person did not approve the plan.".to_string(),
            AskKind::Question => "The person dismissed the question without answering.".to_string(),
            AskKind::Permission => "The person declined this in shprd.".to_string(),
        };
        return json!({
            "hookSpecificOutput": {
                "hookEventName": "PermissionRequest",
                "decision": { "behavior": "deny", "message": message },
            }
        });
    }
    if kind != AskKind::Question {
        return json!({
            "hookSpecificOutput": {
                "hookEventName": "PermissionRequest",
                "decision": { "behavior": "allow" },
            }
        });
    }
    let mut updated = input.as_object().cloned().unwrap_or_else(Map::new);
    let mut answers = Map::new();
    answers.insert(
        question.unwrap_or("Question").to_string(),
        Value::String(answer.trim().to_string()),
    );
    updated.insert("answers".to_string(), Value::Object(answers));
    json!({
        "hookSpecificOutput": {
            "hookEventName": "PermissionRequest",
            "decision": { "behavior": "allow", "updatedInput": Value::Object(updated) },
        }
    })
}

/// The message a worker gets when its `rm` of a variable path is refused.
const DANGEROUS_RM_MESSAGE: &str = "Denied: this rm deletes a path built from a variable that may be empty. \
Rewrite it with a literal path (rm -f /private/tmp/claude-501/<task>/x.rc) or guard the variable \
(rm -f \"${D:?}\"/*.rc), then run it again.";

/// The message when Claude Code cannot follow a `cd` before an `rm`.
const DANGEROUS_RM_CD_MESSAGE: &str = "Denied: Claude Code cannot follow the directory change before this rm, so it cannot tell what would be removed. \
Drop the cd and give the rm an absolute path (rm -rf /abs/path/to/target), then run it again.";

/// The start of Claude Code's own warning on a risky `rm`.
const DANGEROUS_RM_WARNING: &str = "dangerous rm operation";

/// Whether a shell command runs `rm` (as the command word, not as an argument
/// or inside a quoted string) on an argument with an unguarded `$VAR`.
fn has_dangerous_rm(command: &str) -> bool {
    // (text, has an unquoted-or-double-quoted `$`)
    let mut tokens: Vec<(String, bool)> = Vec::new();
    let mut cur = String::new();
    let mut dollar = false;
    let mut quote: Option<char> = None;
    let flush = |cur: &mut String, dollar: &mut bool, tokens: &mut Vec<(String, bool)>| {
        if !cur.is_empty() {
            tokens.push((std::mem::take(cur), *dollar));
        }
        *dollar = false;
    };
    for c in command.chars() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else {
                    if c == '$' && q == '"' {
                        dollar = true;
                    }
                    cur.push(c);
                }
            }
            None => match c {
                '\'' | '"' => quote = Some(c),
                ';' | '&' | '|' | '\n' | '(' | ')' | '{' | '}' => {
                    flush(&mut cur, &mut dollar, &mut tokens);
                    tokens.push((";".to_string(), false));
                }
                c if c.is_whitespace() => flush(&mut cur, &mut dollar, &mut tokens),
                _ => {
                    if c == '$' {
                        dollar = true;
                    }
                    cur.push(c);
                }
            },
        }
    }
    flush(&mut cur, &mut dollar, &mut tokens);

    let mut at_start = true;
    let mut in_rm = false;
    for (text, has_dollar) in &tokens {
        if text == ";" {
            at_start = true;
            in_rm = false;
        } else if at_start {
            let assignment = text.split_once('=').is_some_and(|(name, _)| {
                !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')
            });
            if assignment || matches!(text.as_str(), "sudo" | "command" | "time") {
                continue;
            }
            at_start = false;
            in_rm = matches!(text.as_str(), "rm" | "/bin/rm");
        } else if in_rm && *has_dollar && !text.contains(":?") {
            return true;
        }
    }
    false
}

/// The immediate denial for a Bash `rm` that Claude Code warns about.
///
/// Matches on Claude Code's "Dangerous rm operation" warning text when the
/// payload carries it (its "can't follow the directory changes" wording gets
/// the absolute-path advice), and on a possibly-empty variable path in the
/// command otherwise.
fn dangerous_rm_denial(payload: &Payload) -> Option<Value> {
    if payload.tool != "Bash" {
        return None;
    }
    let command = payload.input.get("command").and_then(Value::as_str);
    let raw = payload.raw.to_lowercase();
    let message = if raw.contains(DANGEROUS_RM_WARNING) {
        if raw.contains("follow the directory change") {
            DANGEROUS_RM_CD_MESSAGE
        } else {
            DANGEROUS_RM_MESSAGE
        }
    } else if command.is_some_and(has_dangerous_rm) {
        DANGEROUS_RM_MESSAGE
    } else {
        return None;
    };
    Some(json!({
        "hookSpecificOutput": {
            "hookEventName": "PermissionRequest",
            "decision": { "behavior": "deny", "message": message },
        }
    }))
}

/// Whether an answer means "no".
///
/// An ask raised with `--kind permission` and no options takes free text, and
/// this is what reads it: anything that did not start with a refusing word
/// allowed, so "don't", "not this one" or "please don't" allowed. Only the first
/// word decides, and the ways a person says no are all of them.
fn is_denial(answer: &str) -> bool {
    let word = answer
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .trim_matches(|c: char| !c.is_ascii_alphabetic())
        .to_ascii_lowercase();
    // An elision of a refusal ("don't", "doesn't", "won't", "can't") is a
    // refusal: the apostrophe is not an alphabetic character.
    let elided = answer.trim_start().to_ascii_lowercase();
    matches!(
        word.as_str(),
        "deny"
            | "denied"
            | "reject"
            | "rejected"
            | "decline"
            | "declined"
            | "no"
            | "nope"
            | "never"
            | "stop"
            | "cancel"
            | "cancelled"
            | "refuse"
            | "refused"
            | "not"
            | "negative"
    ) || elided.starts_with("don't")
        || elided.starts_with("do not")
        || elided.starts_with("dont")
        || elided.starts_with("won't")
        || elided.starts_with("can't")
        || elided.starts_with("doesn't")
        || elided.starts_with("isn't")
        || elided.starts_with("shouldn't")
        || elided.starts_with("mustn't")
}

/// Whether an answer to a permission or a plan means "yes": its first word is an
/// approving one. Anything else, a stray word included, is not an approval.
fn is_approval(answer: &str) -> bool {
    let lower = answer.trim_start().to_ascii_lowercase();
    let word = lower
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .trim_matches(|c: char| !c.is_ascii_alphabetic());
    matches!(
        word,
        "allow"
            | "allowed"
            | "always"
            | "approve"
            | "approved"
            | "yes"
            | "y"
            | "yep"
            | "yeah"
            | "yup"
            | "ok"
            | "okay"
            | "sure"
            | "proceed"
            | "accept"
            | "accepted"
            | "continue"
            | "lgtm"
    ) || lower.starts_with("go ahead")
        || lower.starts_with("do it")
        || lower.starts_with("sounds good")
        || lower.starts_with("looks good")
}

/// An ask id: the time, the process and a counter, so two callers in one
/// millisecond still differ.
fn ask_id(now_ms: u64) -> String {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{now_ms}.{}.{n}", std::process::id())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use serde_json::json;

    use super::{
        Payload, dangerous_rm_denial, decision, find_ask, is_denial, list_line, raise_options,
        show_text, strip_recommended, words,
    };
    use shprd_core::ask::{Ask, AskKind, AskQueue};

    #[test]
    fn list_and_show_print_the_full_question_and_options() {
        let dir = tempfile::tempdir().unwrap();
        let queue = AskQueue::for_repo(dir.path());
        let ask = Ask::new(
            "a-1",
            "T1",
            AskKind::Question,
            "Widen the scope?\nit blocks me",
            5,
        )
        .with_options(vec!["widen".to_string(), "keep".to_string()]);
        queue.raise(&ask).unwrap();
        let found = find_ask(&queue, "a-1", None).unwrap();
        let text = show_text(&found, 10);
        assert!(text.contains("it blocks me"), "{text}");
        assert!(
            text.contains("1. widen") && text.contains("2. keep"),
            "{text}"
        );
        assert!(list_line(&found, 10).contains("T1\ta-1\topen"));
        assert!(find_ask(&queue, "nope", None).is_err());
        assert!(find_ask(&queue, "a-1", Some("T2")).is_err());
    }

    #[test]
    fn a_permission_payload_names_what_the_agent_runs() {
        let payload = Payload {
            tool: "Bash".to_string(),
            input: json!({"command": "cargo test", "description": "Run the tests"}),
            ..Payload::default()
        };
        let made = words(&payload).expect("words");
        assert_eq!(made.kind, AskKind::Permission);
        assert_eq!(made.text, "Run the tests");
        assert_eq!(made.options, vec!["Allow", "Deny"]);
    }

    #[test]
    fn a_dangerous_rm_is_denied_at_once_with_the_rewrite() {
        let bash = |command: &str| Payload {
            tool: "Bash".to_string(),
            input: json!({ "command": command }),
            ..Payload::default()
        };
        let denial = dangerous_rm_denial(&bash("D=/private/tmp/x; rm -f $D/*.rc")).expect("denied");
        let decision = &denial["hookSpecificOutput"]["decision"];
        assert_eq!(decision["behavior"], "deny");
        let message = decision["message"].as_str().unwrap();
        assert!(message.contains("${D:?}") && message.contains("literal path"));
        assert!(dangerous_rm_denial(&bash("rm -rf \"${D}\"/a")).is_some());
        // Guarded, literal and unrelated commands still go to a card.
        assert!(dangerous_rm_denial(&bash("rm -f \"${D:?}\"/*.rc")).is_none());
        assert!(dangerous_rm_denial(&bash("rm -f /private/tmp/x/a.rc")).is_none());
        assert!(dangerous_rm_denial(&bash("echo $D")).is_none());
        assert!(dangerous_rm_denial(&bash("echo rm $D")).is_none());
        assert!(dangerous_rm_denial(&bash("printf 'rm %s' $D")).is_none());
        assert!(dangerous_rm_denial(&bash("echo \"a; rm $D\"")).is_none());
        assert!(dangerous_rm_denial(&bash("cd x && rm -f $D/a")).is_some());
        let other = Payload {
            tool: "Edit".to_string(),
            input: json!({ "command": "rm $D" }),
            ..Payload::default()
        };
        assert!(dangerous_rm_denial(&other).is_none());
    }

    #[test]
    fn claudes_dangerous_rm_warning_text_is_denied_with_the_wording_it_fits() {
        let with = |raw: &str| Payload {
            tool: "Bash".to_string(),
            input: json!({ "command": "cd .shprd && rm -rf proof/*" }),
            raw: raw.to_string(),
        };
        let cd = "Dangerous rm operation on '.shprd/proof/*': Claude Code can't follow the directory changes in this command, so it can't tell what that would remove";
        let denial = dangerous_rm_denial(&with(cd)).expect("denied");
        let message = denial["hookSpecificOutput"]["decision"]["message"]
            .as_str()
            .unwrap();
        assert!(message.contains("Drop the cd") && message.contains("absolute path"));
        let empty = "Dangerous rm operation on possibly-empty variable path";
        let denial = dangerous_rm_denial(&with(empty)).expect("denied");
        assert!(
            denial["hookSpecificOutput"]["decision"]["message"]
                .as_str()
                .unwrap()
                .contains("literal path")
        );
        assert!(dangerous_rm_denial(&with("Run: cargo test")).is_none());
    }

    #[test]
    fn a_raised_plan_offers_approve_and_reject() {
        assert_eq!(raise_options(AskKind::Plan, &[]), vec!["Approve", "Reject"]);
        assert_eq!(
            raise_options(AskKind::Permission, &[]),
            vec!["Allow", "Deny"]
        );
        assert_eq!(
            raise_options(AskKind::Plan, &["Go".to_string()]),
            vec!["Go"]
        );
    }

    #[test]
    fn a_question_payload_keeps_its_first_question_and_choices() {
        let payload = Payload {
            tool: "AskUserQuestion".to_string(),
            input: json!({"questions": [{
                "question": "Which database?",
                "options": [
                    {"label": "SQLite"},
                    {"label": "Postgres (Recommended)"}
                ]
            }]}),
            ..Payload::default()
        };
        let made = words(&payload).expect("words");
        assert_eq!(made.kind, AskKind::Question);
        assert_eq!(made.text, "Which database?");
        assert_eq!(made.question.as_deref(), Some("Which database?"));
        assert_eq!(made.options, vec!["SQLite", "Postgres"]);
    }

    #[test]
    fn a_plan_payload_is_a_plan_to_approve() {
        let payload = Payload {
            tool: "ExitPlanMode".to_string(),
            input: json!({"plan": "1. Add a queue\n2. Add a hook"}),
            ..Payload::default()
        };
        let made = words(&payload).expect("words");
        assert_eq!(made.kind, AskKind::Plan);
        assert!(made.text.contains("Add a queue"));
    }

    #[test]
    fn an_answer_is_denied_only_when_it_says_no() {
        // A `--kind permission` with no options takes free text: every way a
        // person writes "no" must be one, or the answer allows what they refused.
        for answer in [
            "deny",
            "Deny",
            "rejected",
            "no",
            "No.",
            "don't",
            "Don't do that",
            "dont",
            "do not",
            "won't",
            "can't allow this",
            "doesn't look right",
            "never",
            "stop",
            "Not this one",
            "nope",
        ] {
            assert!(is_denial(answer), "{answer}");
        }
        for answer in ["allow", "approve", "yes", "use SQLite"] {
            assert!(!is_denial(answer), "{answer}");
        }
    }

    #[test]
    fn a_permission_is_allowed_only_by_an_answer_that_says_yes() {
        for answer in ["nah", "n", "wait", "hmm", "later", "what?", "", "deny"] {
            let value = decision(AskKind::Permission, None, &json!({}), answer);
            assert_eq!(
                value["hookSpecificOutput"]["decision"]["behavior"], "deny",
                "{answer:?} must not allow"
            );
        }
        for answer in ["allow", "Yes", "y", "ok", "Always allow", "go ahead"] {
            let value = decision(AskKind::Permission, None, &json!({}), answer);
            assert_eq!(
                value["hookSpecificOutput"]["decision"]["behavior"], "allow",
                "{answer:?} allows"
            );
        }
        // A question's free text is still its answer.
        let value = decision(AskKind::Question, Some("Which?"), &json!({}), "use SQLite");
        assert_ne!(value["hookSpecificOutput"]["decision"]["behavior"], "deny");
    }

    #[test]
    fn a_permission_allow_is_the_empty_decision_the_hook_expects() {
        let value = decision(AskKind::Permission, None, &json!({}), "allow");
        assert_eq!(
            value["hookSpecificOutput"]["decision"],
            json!({"behavior": "allow"})
        );
        assert_eq!(
            value["hookSpecificOutput"]["hookEventName"],
            "PermissionRequest"
        );
    }

    #[test]
    fn a_question_answer_goes_back_as_the_tools_answers() {
        let value = decision(
            AskKind::Question,
            Some("Which database?"),
            &json!({"questions": []}),
            "SQLite",
        );
        assert_eq!(
            value["hookSpecificOutput"]["decision"]["updatedInput"]["answers"]["Which database?"],
            "SQLite"
        );
    }

    #[test]
    fn a_denied_plan_says_why() {
        let value = decision(AskKind::Plan, None, &json!({}), "deny");
        assert_eq!(value["hookSpecificOutput"]["decision"]["behavior"], "deny");
        assert!(
            value["hookSpecificOutput"]["decision"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("did not approve"),
            "{value}"
        );
    }

    #[test]
    fn the_recommended_tag_is_taken_off_a_choice() {
        assert_eq!(strip_recommended("Postgres (Recommended)"), "Postgres");
        assert_eq!(strip_recommended("SQLite"), "SQLite");
    }
}
