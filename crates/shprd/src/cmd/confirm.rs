//! Asking a human at a terminal, for the verbs only a human may run.
//!
//! `SHPRD_ACTOR` names who acts, but it is an environment variable, so a pane
//! can claim to be a human by setting it. The terminal is the barrier that
//! holds anyway: an agent's shell tool has no TTY, so a question asked of the
//! terminal is a question only a person can answer. `shprd approve` and the
//! abandon of `shprd run finish --abandon` are both this kind of verb, and both
//! ask here.
//!
//! Only a debug build may answer for the record with `--yes`, which is how the
//! end-to-end tests drive these verbs; a release binary always asks.

use std::io::{BufRead, IsTerminal, Write};

use anyhow::anyhow;

use crate::ctx::CliError;

/// The variable naming who acts, as `ctx` reads it.
///
/// Repeated here because these verbs refuse on the variable itself: an agent
/// pane sets it, so its presence is what makes a pane not a human.
const ACTOR_ENV: &str = "SHPRD_ACTOR";

/// The actor the environment names, read where a verb starts.
///
/// The verbs read this once, at their boundary, and pass it down: the check
/// itself is then a pure comparison the tests can drive with any name, instead
/// of a hidden read of whatever the process inherited.
pub fn named_actor() -> String {
    std::env::var(ACTOR_ENV).unwrap_or_default()
}

/// Whether the terminal may go unasked, which only a debug build allows.
///
/// `--yes` answers the question on the human's behalf, so it needs no
/// terminal, but it is a test affordance: a release build ignores it and
/// always asks. That keeps `--yes` unable to turn a pane into a human, and
/// leaves the TTY check as the barrier that holds when `SHPRD_ACTOR` is
/// missing.
pub fn may_skip_tty(yes: bool) -> bool {
    yes && cfg!(debug_assertions)
}

/// A step only the person takes, as a refusal names it to an agent.
///
/// Each carries a stable code and the board button that does it, so a
/// coordinator maps the code to one line naming the button. A refusal never
/// prints a shell command or a key path: an agent has no terminal to hand the
/// person, and the person's own terminal needs no hint to press a button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NeedsPerson {
    /// Approving a pull request or a task's landing.
    Approve,
    /// Dropping a task.
    Drop,
    /// Setting a rule aside for a task.
    Override,
    /// Clearing an agent's dry mark.
    Readmit,
    /// Abandoning work to end or close a run.
    Abandon,
    /// A setting only the person writes.
    Settings,
    /// A question only a person at a terminal can answer.
    Confirm,
}

impl NeedsPerson {
    /// Every code, for the tests that check the prompt and the refusals.
    #[cfg(test)]
    pub const ALL: [NeedsPerson; 7] = [
        Self::Approve,
        Self::Drop,
        Self::Override,
        Self::Readmit,
        Self::Abandon,
        Self::Settings,
        Self::Confirm,
    ];

    /// The stable code a refusal starts with.
    pub fn code(self) -> &'static str {
        match self {
            Self::Approve => "needs_person.approve",
            Self::Drop => "needs_person.drop",
            Self::Override => "needs_person.override",
            Self::Readmit => "needs_person.readmit",
            Self::Abandon => "needs_person.abandon",
            Self::Settings => "needs_person.settings",
            Self::Confirm => "needs_person.confirm",
        }
    }

    /// The board action that does it.
    pub fn button(self) -> &'static str {
        match self {
            Self::Approve => "Approve & merge on the run's pull request",
            Self::Drop => "Drop on the task's row",
            Self::Override => "Override on the task's row",
            Self::Readmit => "Readmit on the agent's row",
            Self::Abandon => "Close run or End run in the run strip",
            Self::Settings => "the setting in Settings",
            Self::Confirm => "Confirm on the proposal card",
        }
    }

    /// The refusal text: the code, what is refused, and the button to press.
    pub fn refusal(self, act: &str) -> CliError {
        CliError::Invalid(anyhow!("{}", self.message(act)))
    }

    /// The refusal's text without the error wrapper.
    pub fn message(self, act: &str) -> String {
        format!(
            "{}: only the person {act}. They press {} on the board: say so in one line and carry on. Nothing was changed",
            self.code(),
            self.button()
        )
    }
}

/// Whether the caller is a person at their own terminal.
pub fn at_own_terminal() -> bool {
    std::io::stdin().is_terminal()
}

/// Refuses unless a human is the one acting.
///
/// `named` is what the environment said, read by the caller at the verb's
/// boundary; an agent pane fails here whatever `--as` says, because this check
/// is about the variable itself. `act` completes "only the person ..." (`approves
/// a pull request`), and `need` names the code and board button. This
/// is the check that does not depend on the terminal.
pub fn require_human(named: &str, act: &str, need: NeedsPerson) -> Result<(), CliError> {
    let named = named.trim();
    if !named.is_empty() && named != "human" {
        return Err(need.refusal(act));
    }
    Ok(())
}

/// Asks the question on the terminal and reads the answer.
///
/// `verb` is the command the refusal names, e.g. `shprd approve`: a reader who
/// hit it has to be told where the question is answerable. Without a terminal
/// there is nobody to ask, so the answer would be a guess: that is a refusal,
/// not a default.
pub fn ask_human(_verb: &str, question: &str) -> Result<bool, CliError> {
    if !at_own_terminal() {
        return Err(NeedsPerson::Confirm.refusal("answers this question at a terminal"));
    }
    print!("{question}");
    std::io::stdout()
        .flush()
        .map_err(|err| CliError::other(anyhow!(err).context("writing the question")))?;
    let mut answer = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut answer)
        .map_err(|err| CliError::other(anyhow!(err).context("reading the answer")))?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes" | "YES" | "Yes"))
}

/// The question, asked unless this build may skip it, reduced to yes or no.
///
/// The answer is all the caller gets: what a 'no' means is the caller's
/// decision, and a skipped question counts as a yes, not as a guess.
pub fn answered(yes: bool, verb: &str, question: &str) -> Result<bool, CliError> {
    if may_skip_tty(yes) {
        return Ok(true);
    }
    ask_human(verb, question)
}

#[cfg(test)]
mod tests {
    use anyhow::{Context, Result};

    use super::{NeedsPerson, may_skip_tty, require_human};

    /// The actor check, from the inside: the name is injected, so the test
    /// says nothing about whatever `SHPRD_ACTOR` the process inherited.
    #[test]
    fn only_a_named_human_may_act() -> Result<()> {
        assert!(require_human("", "abandons a run", NeedsPerson::Abandon).is_ok());
        assert!(require_human("human", "abandons a run", NeedsPerson::Abandon).is_ok());
        assert!(require_human(" human ", "abandons a run", NeedsPerson::Abandon).is_ok());

        let err = require_human("engine", "abandons a run", NeedsPerson::Abandon)
            .err()
            .context("an engine may not abandon a run")?;
        assert_eq!(err.exit_code(), 2, "{err}");
        assert!(
            err.to_string()
                .starts_with("invalid: needs_person.abandon:"),
            "{err}"
        );
        assert!(err.to_string().contains("Close run"), "{err}");
        Ok(())
    }

    /// No refusal an agent reads carries a shell command or a key path, and
    /// each names its own code and a board button.
    #[test]
    fn every_refusal_names_a_code_and_a_button_and_no_command() {
        for need in NeedsPerson::ALL {
            let text = need.refusal("does it").to_string();
            assert!(text.contains(need.code()), "{text}");
            assert!(text.contains(need.button()), "{text}");
            for banned in ["`", "shprd ", "user.key", "--user-key", "SHPRD_", "--as "] {
                assert!(!text.contains(banned), "{banned:?} in {text}");
            }
        }
    }

    /// The approve refusal names the label the desktop and web boards show on
    /// the run's pull request button.
    #[test]
    fn the_approve_refusal_names_the_board_button_label() {
        let label = "Approve & merge";
        let text = NeedsPerson::Approve
            .refusal("approves a pull request")
            .to_string();
        assert!(text.contains(&format!("press {label} on")), "{text}");
        let desktop = include_str!("../../../../host/herdr-desktop/mods/shprd-tasks/main.js");
        let web = include_str!("../../../../web/src/tasks/TasksScreen.tsx");
        assert!(
            desktop.contains(&format!("\"{label}\"")),
            "desktop label moved"
        );
        assert!(web.contains(&format!("\"{label}\"")), "web label moved");
        let prompt = include_str!("../../../../data/templates/assistant.md");
        assert!(prompt.contains(&format!("`needs_person.approve`: press {label}")));
    }

    /// The coordinator prompt maps every code a refusal can carry to a line.
    #[test]
    fn the_coordinator_prompt_names_every_code() {
        let prompt = include_str!("../../../../data/templates/assistant.md");
        for need in NeedsPerson::ALL {
            assert!(
                prompt.contains(&format!("`{}`", need.code())),
                "{}",
                need.code()
            );
        }
    }

    /// The terminal check, from the inside: only a debug build may skip it.
    #[test]
    fn only_a_debug_build_may_skip_the_terminal() {
        assert!(
            !may_skip_tty(false),
            "without --yes the question is always asked"
        );
        assert_eq!(
            may_skip_tty(true),
            cfg!(debug_assertions),
            "a release build ignores --yes and still asks"
        );
    }

    /// The same statement the way a release build reads it, so the assertion
    /// above cannot be satisfied by a `true` that only tests provide.
    #[cfg(not(debug_assertions))]
    #[test]
    fn a_release_build_cannot_be_told_to_skip_the_terminal() {
        assert!(!may_skip_tty(true), "--yes does not bypass the TTY check");
    }

    /// A debug build does honour `--yes`, which is what `tests/land.rs` uses.
    #[cfg(debug_assertions)]
    #[test]
    fn a_debug_build_honours_yes_for_the_tests() {
        assert!(may_skip_tty(true));
    }
}
