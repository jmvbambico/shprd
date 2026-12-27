//! The prompts' tests: first use, the upgrade of an untouched old default, an
//! edit that is never lost, reset, and the file behind a `prompt:` reference.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use tempfile::TempDir;

use super::*;

/// A temp prompts directory.
fn dir() -> TempDir {
    TempDir::new().expect("a temp prompts dir")
}

/// The shipped worker prompt.
fn worker() -> &'static ShippedPrompt {
    shipped_prompt("worker").expect("the worker prompt is shipped")
}

/// The file the worker prompt is installed at, in `dir`.
fn worker_path(dir: &Path) -> PathBuf {
    path_of(dir, "worker")
}

#[test]
fn first_use_writes_the_shipped_words() {
    let temp = dir();
    let installed = ensure(temp.path(), "worker").expect("the first use installs the prompt");
    assert_eq!(installed.change, Change::Created, "{installed:?}");
    assert_eq!(installed.state, State::Default, "{installed:?}");
    assert_eq!(installed.text, worker().text);
    let on_disk = std::fs::read_to_string(worker_path(temp.path())).expect("the file is there");
    assert_eq!(on_disk, worker().text, "the file holds the shipped words");
}

#[test]
fn a_second_use_leaves_the_file_alone() {
    let temp = dir();
    ensure(temp.path(), "worker").expect("first use");
    let again = ensure(temp.path(), "worker").expect("second use");
    assert_eq!(again.change, Change::Kept, "{again:?}");
    assert_eq!(again.state, State::Default, "{again:?}");
}

#[test]
fn an_untouched_old_default_is_upgraded() {
    let temp = dir();
    // An install from a build whose worker words were the first draft: the file
    // is byte-identical to a retired default and nobody edited it.
    std::fs::write(worker_path(temp.path()), WORKER_FIRST).expect("an old install");
    let installed = ensure(temp.path(), "worker").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
    assert_eq!(installed.text, worker().text, "today's words won");
    let on_disk = std::fs::read_to_string(worker_path(temp.path())).expect("the file is there");
    assert_eq!(on_disk, worker().text, "the upgrade reached the disk");
}

#[test]
fn an_edited_file_is_never_overwritten() {
    let temp = dir();
    std::fs::write(worker_path(temp.path()), "my own words\n").expect("an edit");
    for _ in 0..2 {
        let installed = ensure(temp.path(), "worker").expect("the file is read");
        assert_eq!(installed.change, Change::Kept, "{installed:?}");
        assert_eq!(installed.state, State::Edited, "{installed:?}");
        assert_eq!(installed.text, "my own words\n");
    }
    let on_disk = std::fs::read_to_string(worker_path(temp.path())).expect("the file is there");
    assert_eq!(on_disk, "my own words\n", "the edit survived");
}

#[test]
fn reset_puts_the_shipped_words_back() {
    let temp = dir();
    std::fs::write(worker_path(temp.path()), "my own words\n").expect("an edit");
    let installed = reset(temp.path(), "worker").expect("reset");
    assert_eq!(installed.change, Change::Reset, "{installed:?}");
    assert_eq!(installed.state, State::Default, "{installed:?}");
    assert_eq!(installed.text, worker().text);
    assert_eq!(
        std::fs::read_to_string(worker_path(temp.path())).expect("the file is there"),
        worker().text
    );
    let again = reset(temp.path(), "worker").expect("a second reset");
    assert_eq!(again.change, Change::Unchanged, "{again:?}");
}

#[test]
fn a_write_saves_the_persons_words() {
    let temp = dir();
    let written = write(temp.path(), "worker", "mine\n").expect("a write");
    assert_eq!(written.change, Change::Written, "{written:?}");
    assert_eq!(written.state, State::Edited, "{written:?}");
    let again = write(temp.path(), "worker", "mine\n").expect("the same write");
    assert_eq!(again.change, Change::Unchanged, "{again:?}");
    let shipped_words = write(temp.path(), "worker", worker().text).expect("the shipped words");
    assert_eq!(shipped_words.state, State::Default, "{shipped_words:?}");
}

#[test]
fn a_custom_prompt_is_read_and_a_missing_one_is_refused() {
    let temp = dir();
    let missing = ensure(temp.path(), "docs").expect_err("no words to invent");
    let text = missing.to_string();
    assert!(text.contains("no prompt `docs`"), "{text}");
    assert!(
        text.contains("docs.md"),
        "the refusal names the file: {text}"
    );
    assert!(text.contains("worker"), "and the ones that exist: {text}");

    write(temp.path(), "docs", "write the docs\n").expect("the person's prompt");
    let installed = ensure(temp.path(), "docs").expect("the file is read");
    assert_eq!(installed.text, "write the docs\n");
    assert!(!installed.shipped, "a custom prompt is not shipped");
    assert_eq!(installed.state, State::Edited, "{installed:?}");
}

/// The prompts a listing holds, dropping their prose.
fn listed_ids(dir: &Path) -> Vec<String> {
    list(dir)
        .expect("list")
        .into_iter()
        .map(|listed| match listed {
            Listed::Prompt(installed) => installed.id,
            Listed::Unreadable { id, .. } => id,
        })
        .collect()
}

#[test]
fn list_writes_every_shipped_prompt_and_finds_the_persons_own() {
    let temp = dir();
    write(temp.path(), "docs", "write the docs\n").expect("the person's prompt");
    let ids = listed_ids(temp.path());
    assert_eq!(ids, ["assistant", "worker", "reviewer", "backup", "docs"]);
    for id in &ids {
        assert!(
            temp.path().join(format!("{id}.md")).exists(),
            "{id} was written on first use"
        );
    }
}

#[test]
fn an_unreadable_prompt_is_listed_with_its_reason() {
    let temp = dir();
    std::fs::write(temp.path().join("broken.md"), [0xff, 0xfe, 0x00]).expect("a broken file");
    let listed = list(temp.path()).expect("list");
    let broken = listed
        .iter()
        .find_map(|entry| match entry {
            Listed::Unreadable { id, path, reason } => Some((id, path, reason)),
            _ => None,
        })
        .expect("a file that cannot be read is still listed");
    assert_eq!(broken.0, "broken");
    assert_eq!(broken.1, &temp.path().join("broken.md"));
    assert!(broken.2.contains("not UTF-8 text"), "{}", broken.2);
    assert!(
        listed.iter().any(|entry| matches!(
            entry,
            Listed::Prompt(installed) if installed.id == "worker"
        )),
        "the readable prompts are listed as usual"
    );
}

#[test]
fn the_coordinator_is_the_assistant_prompt() {
    let coordinator = shipped_prompt("coordinator").expect("the coordinator is shipped");
    assert_eq!(coordinator.id, "assistant");
    assert_eq!(coordinator.role, "coordinator");
    assert_eq!(canonical("coordinator"), "assistant");
    assert_eq!(
        path_of(Path::new("/p"), "coordinator").file_name(),
        Some("assistant.md".as_ref())
    );
}

#[test]
fn an_id_that_could_leave_the_prompts_directory_is_refused() {
    let temp = dir();
    for bad in ["../worker", "a/b", "worker.md", ""] {
        let error = ensure(temp.path(), bad).expect_err("a bad id is refused");
        assert!(matches!(error, PromptError::BadId { .. }), "{bad}: {error}");
    }
}

#[test]
fn a_reference_reads_an_id_or_a_path() {
    let temp = dir();
    let home = TempDir::new().expect("a temp home");
    let by_id = PromptRef::parse("prompt:worker").expect("an id");
    assert_eq!(
        by_id
            .read(temp.path(), home.path())
            .expect("the shipped prompt"),
        strip_leading_comment(worker().text)
    );

    let file = temp.path().join("notes.md");
    std::fs::write(&file, "notes\n").expect("a file");
    let absolute = PromptRef::parse(file.to_str().expect("a utf-8 path")).expect("a path");
    assert_eq!(
        absolute
            .read(temp.path(), home.path())
            .expect("the file is read"),
        "notes\n"
    );

    std::fs::write(home.path().join("mine.md"), "mine\n").expect("a file in home");
    let tilde = PromptRef::parse("~/mine.md").expect("a path");
    assert_eq!(
        tilde
            .read(temp.path(), home.path())
            .expect("the file is read"),
        "mine\n",
        "a ~ in a role's prompt is the home directory"
    );

    assert!(matches!(
        PromptRef::parse("prompt:"),
        Err(PromptError::BadRef { .. })
    ));
    assert!(matches!(
        PromptRef::parse("  "),
        Err(PromptError::BadRef { .. })
    ));
}

#[test]
fn a_read_failure_names_the_file_once_and_keeps_its_cause() {
    let temp = dir();
    let home = TempDir::new().expect("a temp home");
    let missing = temp.path().join("gone.md");
    let reference = PromptRef::parse(missing.to_str().expect("a utf-8 path")).expect("a path");
    let error = reference
        .read(temp.path(), home.path())
        .expect_err("the file is not there");
    assert_eq!(
        error.to_string(),
        format!("cannot read {}", missing.display())
    );
    assert!(
        std::error::Error::source(&error).is_some(),
        "the OS error stays in the chain, so a caller can still see why"
    );
}

#[test]
fn the_worker_first_digest_is_the_listed_one() {
    assert_eq!(digest(WORKER_FIRST.as_bytes()), WORKER_FIRST_DIGEST);
    assert!(
        worker().old.contains(&WORKER_FIRST_DIGEST),
        "the retired default is in the worker's list"
    );
    assert!(WORKER_FIRST.as_bytes() != worker().text.as_bytes());
}

#[test]
fn the_worker_m9_digest_is_the_listed_one() {
    assert_eq!(digest(WORKER_M9.as_bytes()), WORKER_M9_DIGEST);
    assert!(
        worker().old.contains(&WORKER_M9_DIGEST),
        "the retired default is in the worker's list"
    );
    assert!(WORKER_M9.as_bytes() != worker().text.as_bytes());
}

#[test]
fn the_worker_m9_asks_digest_is_the_listed_one() {
    assert_eq!(digest(WORKER_M9_ASKS.as_bytes()), WORKER_M9_ASKS_DIGEST);
    assert!(
        worker().old.contains(&WORKER_M9_ASKS_DIGEST),
        "the retired default is in the worker's list"
    );
    assert!(WORKER_M9_ASKS.as_bytes() != worker().text.as_bytes());
}

#[test]
fn the_worker_m9_proof_digest_is_the_listed_one() {
    assert_eq!(digest(WORKER_M9_PROOF.as_bytes()), WORKER_M9_PROOF_DIGEST);
    assert!(
        worker().old.contains(&WORKER_M9_PROOF_DIGEST),
        "the retired default is in the worker's list"
    );
    assert!(WORKER_M9_PROOF.as_bytes() != worker().text.as_bytes());
}

/// A build that installed the wording which put the proof rule after the
/// hand-in rule upgrades it: a hand-in is spent once, so the rule has to be
/// read before the report.
#[test]
fn an_untouched_proof_default_is_upgraded() {
    let temp = dir();
    std::fs::write(worker_path(temp.path()), WORKER_M9_PROOF).expect("an old install");
    let installed = ensure(temp.path(), "worker").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
    assert_eq!(installed.text, worker().text, "today's words won");
}

#[test]
fn the_worker_m10_proof_digest_is_the_listed_one() {
    assert_eq!(digest(WORKER_M10_PROOF.as_bytes()), WORKER_M10_PROOF_DIGEST);
    assert!(
        worker().old.contains(&WORKER_M10_PROOF_DIGEST),
        "the retired default is in the worker's list"
    );
    assert!(WORKER_M10_PROOF.as_bytes() != worker().text.as_bytes());
}

/// The wording which named `--proof` but not where the artifact lives upgrades
/// too: a proof outside the worktree is one the reviewer cannot open.
#[test]
fn an_untouched_m10_proof_default_is_upgraded() {
    let temp = dir();
    std::fs::write(worker_path(temp.path()), WORKER_M10_PROOF).expect("an old install");
    let installed = ensure(temp.path(), "worker").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
    assert!(
        installed.text.contains("inside your worktree"),
        "the artifact has a place to live in today's words: {}",
        installed.text
    );
}

#[test]
fn the_reviewers_m9_asks_digest_is_the_listed_one() {
    let reviewer = shipped_prompt("reviewer").expect("the reviewer prompt is shipped");
    assert_eq!(digest(REVIEWER_M9_ASKS.as_bytes()), REVIEWER_M9_ASKS_DIGEST);
    assert!(
        reviewer.old.contains(&REVIEWER_M9_ASKS_DIGEST),
        "the retired default is in the reviewer's list"
    );
    assert!(REVIEWER_M9_ASKS.as_bytes() != reviewer.text.as_bytes());
}

/// The reviewer's words now point at the asks the packet carries, so an
/// install of the older wording is upgraded rather than left without them.
#[test]
fn an_untouched_reviewer_default_is_upgraded() {
    let temp = dir();
    let path = path_of(temp.path(), "reviewer");
    std::fs::write(&path, REVIEWER_M9_ASKS).expect("an old install");
    let installed = ensure(temp.path(), "reviewer").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
    assert_eq!(
        installed.text,
        shipped_prompt("reviewer").expect("shipped").text,
        "today's words won"
    );
}

/// A build that installed the wording which only knew the CLI's question tool
/// upgrades it: the ask route is the program's, and the old words say otherwise.
#[test]
fn an_untouched_asks_default_is_upgraded() {
    let temp = dir();
    std::fs::write(worker_path(temp.path()), WORKER_M9_ASKS).expect("an old install");
    let installed = ensure(temp.path(), "worker").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
    assert_eq!(installed.text, worker().text, "today's words won");
}

#[test]
fn the_backup_m9_asks_digest_is_the_listed_one() {
    let backup = shipped_prompt("backup").expect("the backup prompt is shipped");
    assert_eq!(digest(BACKUP_M9_ASKS.as_bytes()), BACKUP_M9_ASKS_DIGEST);
    assert!(
        backup.old.contains(&BACKUP_M9_ASKS_DIGEST),
        "the retired default is in the backup's list"
    );
    assert!(BACKUP_M9_ASKS.as_bytes() != backup.text.as_bytes());
}

#[test]
fn the_coordinators_m9_asks_digest_is_the_listed_one() {
    let assistant = shipped_prompt("assistant").expect("the coordinator prompt is shipped");
    assert_eq!(
        digest(ASSISTANT_M9_ASKS.as_bytes()),
        ASSISTANT_M9_ASKS_DIGEST
    );
    assert!(
        assistant.old.contains(&ASSISTANT_M9_ASKS_DIGEST),
        "the retired default is in the coordinator's list"
    );
    assert!(ASSISTANT_M9_ASKS.as_bytes() != assistant.text.as_bytes());
}

#[test]
fn the_coordinators_asks_raise_digest_is_the_listed_one() {
    let assistant = shipped_prompt("assistant").expect("the coordinator prompt is shipped");
    assert_eq!(
        digest(ASSISTANT_ASKS_RAISE.as_bytes()),
        ASSISTANT_ASKS_RAISE_DIGEST
    );
    assert!(
        assistant.old.contains(&ASSISTANT_ASKS_RAISE_DIGEST),
        "the retired default is in the coordinator's list"
    );
    assert!(ASSISTANT_ASKS_RAISE.as_bytes() != assistant.text.as_bytes());
}

/// A build that installed the wording which sent a hookless coordinator to
/// `shprd ask raise` upgrades it: that verb needs a task, and a coordinator has
/// none, so the route it promised could not work.
#[test]
fn an_untouched_asks_raise_default_is_upgraded() {
    let temp = dir();
    let path = path_of(temp.path(), "assistant");
    std::fs::write(&path, ASSISTANT_ASKS_RAISE).expect("an old install");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
    assert_eq!(
        installed.text,
        shipped_prompt("assistant").expect("shipped").text,
        "today's words won"
    );
}

/// The coordinator has no task (`$SHPRD_TASK` is set only for a task), so its
/// run-wide question must name a verb that works without one: `shprd agent
/// escalate` takes no task and shows on the board as waiting for the person.
#[test]
fn the_coordinator_is_not_sent_to_the_task_only_raise_verb() {
    let assistant = shipped_prompt("assistant").expect("the coordinator prompt is shipped");
    let text = assistant.text;
    assert!(
        text.contains("shprd agent escalate"),
        "the coordinator needs a verb that takes no task: {text}"
    );
    assert!(
        !text.contains("with `shprd ask raise`"),
        "`ask raise` needs a task the coordinator has not got: {text}"
    );
    // The task-only verb may still be named, but only as something a task's
    // question uses, with the reason spelled out.
    assert!(
        text.contains("`shprd ask raise` needs one"),
        "the wording must say why a card is not the coordinator's route: {text}"
    );
}

/// The worker's words point at the brief for the mechanism, because only the
/// brief knows the program's harness; naming one CLI's tool would be wrong for
/// every other program.
#[test]
fn the_worker_prompt_points_at_the_brief_for_how_to_ask() {
    let text = worker().text;
    assert!(text.contains("`Asking the person` section"), "{text}");
    assert!(
        !text.contains("ask with your CLI's own question tool"),
        "the mechanism is the brief's to name: {text}"
    );
}

#[test]
fn the_worker_prompt_hands_in_and_never_starts_its_own_review() {
    // Decided in prose: the worker hands in; the engine reviews. A brief that
    // told the worker to run the review itself would be a wrong instruction.
    let text = worker().text;
    assert!(
        !text.contains("shprd agent review"),
        "the worker is not told to review: {text}"
    );
    assert!(
        text.contains("Reviewing is the engine's job"),
        "the review belongs to the engine: {text}"
    );
    assert!(
        text.contains("hand in"),
        "the worker's job is to hand in: {text}"
    );
}

#[test]
fn every_shipped_prompt_credits_shepherdr() {
    for prompt in shipped() {
        assert!(
            prompt.text.starts_with("<!--"),
            "{} starts with its credit",
            prompt.id
        );
        assert!(
            prompt.text.contains("eliasstravik/shepherdr") && prompt.text.contains("MIT"),
            "{} names the source and its licence",
            prompt.id
        );
        assert!(
            !prompt.text.trim_end().is_empty(),
            "{} has words",
            prompt.id
        );
    }
}

#[test]
fn the_config_root_prefers_the_xdg_setting_over_the_home_one() {
    // The production rule, with the environment's value handed in: a set
    // `$XDG_CONFIG_HOME` wins and an unset or empty one falls back to
    // `<home>/.config`.
    assert_eq!(
        config_home(Path::new("/home/me"), Some(OsStr::new("/xdg/config"))),
        Path::new("/xdg/config")
    );
    assert_eq!(
        config_home(Path::new("/home/me"), None),
        Path::new("/home/me/.config")
    );
    assert_eq!(
        config_home(Path::new("/home/me"), Some(OsStr::new(""))),
        Path::new("/home/me/.config"),
        "an empty setting is unset"
    );
}

#[test]
fn the_prompts_directory_sits_under_the_config_root() {
    assert_eq!(
        prompts_dir(&config_home(Path::new("/home/me"), None)),
        Path::new("/home/me/.config/shprd/prompts")
    );
    assert_eq!(
        prompts_dir(&config_home(
            Path::new("/home/me"),
            Some(OsStr::new("/xdg"))
        )),
        Path::new("/xdg/shprd/prompts")
    );
}

/// SHPR-66: every role's words open by saying it is shprd's, so another
/// product's session note in the same CLI cannot make it answer as that one.
#[test]
fn every_role_opens_with_who_it_is() {
    for (id, first) in [
        ("assistant", "You are shprd's coordinator"),
        ("worker", "You are a shprd worker"),
        ("reviewer", "You are a shprd reviewer"),
        ("backup", "You are a shprd worker taking over"),
    ] {
        let text = shipped_prompt(id).expect("shipped").text;
        let body = text.split("-->").nth(1).expect("a licence header");
        assert!(body.trim_start().starts_with(first), "{id}: {body:.80}");
        assert!(!body.contains("Shepherdr"), "{id} names no other product");
    }
}

#[test]
fn the_pre_identity_defaults_are_retired_and_upgrade() {
    for (id, old, old_digest) in [
        (
            "assistant",
            ASSISTANT_PRE_IDENTITY,
            ASSISTANT_PRE_IDENTITY_DIGEST,
        ),
        ("worker", WORKER_PRE_IDENTITY, WORKER_PRE_IDENTITY_DIGEST),
        (
            "reviewer",
            REVIEWER_PRE_IDENTITY,
            REVIEWER_PRE_IDENTITY_DIGEST,
        ),
    ] {
        let shipped = shipped_prompt(id).expect("shipped");
        assert_eq!(digest(old.as_bytes()), old_digest, "{id}");
        assert!(shipped.old.contains(&old_digest), "{id}");
        let temp = dir();
        std::fs::create_dir_all(temp.path()).expect("dir");
        std::fs::write(temp.path().join(format!("{id}.md")), old).expect("an old install");
        let installed = ensure(temp.path(), id).expect("the upgrade runs");
        assert_eq!(installed.change, Change::Upgraded, "{id}: {installed:?}");
    }
}

/// SHPR-71: the identity-era coordinator wording is retired and upgrades.
#[test]
fn the_identity_era_coordinator_words_are_retired_and_upgrade() {
    let shipped = shipped_prompt("assistant").expect("shipped");
    assert_eq!(
        digest(ASSISTANT_M11_IDENTITY.as_bytes()),
        ASSISTANT_M11_IDENTITY_DIGEST
    );
    assert!(shipped.old.contains(&ASSISTANT_M11_IDENTITY_DIGEST));
    assert!(ASSISTANT_M11_IDENTITY != shipped.text);
    let temp = dir();
    std::fs::create_dir_all(temp.path()).expect("dir");
    std::fs::write(temp.path().join("assistant.md"), ASSISTANT_M11_IDENTITY)
        .expect("an old install");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

/// SHPR-71: whatever the ask's wording, the coordinator makes tasks and never
/// edits; several items are several tasks; a dependency is `--dep`; a question
/// the person wants asked is the task's first acceptance line.
#[test]
fn the_coordinator_turns_described_work_into_tasks() {
    let text = shipped_prompt("assistant").expect("shipped").text;
    for needed in [
        "answered directly in chat",
        "is not a request",
        "Non-development work",
        "hand it to that role instead",
        "**Development work**",
        "\"just fix this typo\"",
        "add no task",
        "a drafted reply in chat",
        "one task per item",
        "`--dep <ID>`",
        "asks the person that question before it changes anything",
        "Questions about the repository are yours to answer by reading it",
    ] {
        assert!(text.contains(needed), "the brief must say {needed:?}");
    }
    for gone in [
        "Never create, edit, move or delete a file",
        "may refuse your edit tools",
        "around that with the shell",
    ] {
        assert!(!text.contains(gone), "the brief must not say {gone:?}");
    }
}

/// SHPR-74: the tasks-only coordinator wording is retired and upgrades.
#[test]
fn the_tasks_only_coordinator_words_are_retired_and_upgrade() {
    let shipped = shipped_prompt("assistant").expect("shipped");
    assert_eq!(
        digest(ASSISTANT_M11_TASKS_ONLY.as_bytes()),
        ASSISTANT_M11_TASKS_ONLY_DIGEST
    );
    assert!(shipped.old.contains(&ASSISTANT_M11_TASKS_ONLY_DIGEST));
    assert!(ASSISTANT_M11_TASKS_ONLY != shipped.text);
    let temp = dir();
    std::fs::create_dir_all(temp.path()).expect("dir");
    std::fs::write(temp.path().join("assistant.md"), ASSISTANT_M11_TASKS_ONLY)
        .expect("an old install");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

/// SHP-25: no task is accepted one by one. The coordinator says the flow (goal,
/// delegate, work, review, the run's pull request is ready, the person approves)
/// and never points at a per-task Accept, a command or the forge.
#[test]
fn the_coordinator_says_the_flow_and_no_per_task_accept() {
    let shipped = shipped_prompt("assistant").expect("shipped");
    let text = &shipped.text;
    assert!(text.contains("the person gives a goal"), "{text}");
    assert!(text.contains("the run's pull request is ready"), "{text}");
    assert!(text.contains("the person approves that one pull request"));
    assert!(text.contains("never accepts a single task"));
    assert!(text.contains("listed under its own heading"));
    assert!(text.contains("Never tell them to run `shprd approve`"));
    for gone in [
        "Accept it in the Tasks pane",
        "their Accept",
        "Rounds before the coordinator looks",
    ] {
        assert!(
            !text.contains(gone),
            "the coordinator prompt still says {gone:?}"
        );
    }
    assert_eq!(
        digest(ASSISTANT_M14_PRE_NO_ACCEPT.as_bytes()),
        ASSISTANT_M14_PRE_NO_ACCEPT_DIGEST
    );
    assert!(shipped.old.contains(&ASSISTANT_M14_PRE_NO_ACCEPT_DIGEST));
    let temp = dir();
    std::fs::create_dir_all(temp.path()).expect("dir");
    std::fs::write(
        temp.path().join("assistant.md"),
        ASSISTANT_M14_PRE_NO_ACCEPT,
    )
    .expect("an old install");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

/// SHP-39: no line of the coordinator prompt calls a reviewed task ready for the
/// person to Accept; a reviewed task lands by itself.
#[test]
fn the_coordinator_no_longer_calls_a_reviewed_task_ready_to_accept() {
    let shipped = shipped_prompt("assistant").expect("shipped");
    let text = &shipped.text;
    assert!(text.contains("it lands by itself once its checks pass"));
    for gone in ["ready for the person to Accept", "only one who accepts"] {
        assert!(!text.contains(gone), "still says {gone:?}");
    }
    assert_eq!(
        digest(ASSISTANT_M14_PRE_READY_ACCEPT.as_bytes()),
        ASSISTANT_M14_PRE_READY_ACCEPT_DIGEST
    );
    assert!(shipped.old.contains(&ASSISTANT_M14_PRE_READY_ACCEPT_DIGEST));
    let temp = dir();
    std::fs::create_dir_all(temp.path()).expect("dir");
    std::fs::write(
        temp.path().join("assistant.md"),
        ASSISTANT_M14_PRE_READY_ACCEPT,
    )
    .expect("an old install");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

/// SHP-25: the worker no longer says the person's accept lands a task.
#[test]
fn the_worker_prompt_says_the_engine_lands_a_task() {
    let shipped = shipped_prompt("worker").expect("shipped");
    assert!(!shipped.text.contains("the person's accept"));
    assert!(shipped.text.contains("the engine lands it"));
    assert_eq!(
        digest(WORKER_M14_PRE_NO_ACCEPT.as_bytes()),
        WORKER_M14_PRE_NO_ACCEPT_DIGEST
    );
    assert!(shipped.old.contains(&WORKER_M14_PRE_NO_ACCEPT_DIGEST));
    let temp = dir();
    std::fs::create_dir_all(temp.path()).expect("dir");
    std::fs::write(temp.path().join("worker.md"), WORKER_M14_PRE_NO_ACCEPT)
        .expect("an old install");
    let installed = ensure(temp.path(), "worker").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

/// SHPR-79: the coordinator uses only shprd's verbs, and the wording that
/// did not forbid them is retired and upgrades.
#[test]
fn the_coordinator_uses_only_shprd_verbs_and_the_old_words_upgrade() {
    let shipped = shipped_prompt("assistant").expect("shipped");
    for needed in [
        "Use only the `shprd` commands named here",
        "ignore any other tool's task, board or settings commands",
        "Every task is made with `shprd agent task add`",
    ] {
        assert!(
            shipped.text.contains(needed),
            "the brief must say {needed:?}"
        );
    }
    assert_eq!(
        digest(ASSISTANT_M11_ACCEPT.as_bytes()),
        ASSISTANT_M11_ACCEPT_DIGEST
    );
    assert!(shipped.old.contains(&ASSISTANT_M11_ACCEPT_DIGEST));
    let temp = dir();
    std::fs::create_dir_all(temp.path()).expect("dir");
    std::fs::write(temp.path().join("assistant.md"), ASSISTANT_M11_ACCEPT).expect("an old install");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

#[test]
fn the_pre_shpr83_assistant_digest_is_the_listed_one() {
    let assistant = shipped_prompt("assistant").expect("shipped");
    assert_eq!(
        digest(ASSISTANT_PRE_SHPR83.as_bytes()),
        ASSISTANT_PRE_SHPR83_DIGEST
    );
    assert!(assistant.old.contains(&ASSISTANT_PRE_SHPR83_DIGEST));
}

/// The text shipped before SHPR-83 read `edited` forever; it upgrades now.
#[test]
fn an_untouched_pre_shpr83_assistant_is_upgraded() {
    let temp = dir();
    std::fs::write(path_of(temp.path(), "assistant"), ASSISTANT_PRE_SHPR83).expect("old install");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
    assert_eq!(installed.state, State::Default);
    assert_eq!(
        installed.text,
        shipped_prompt("assistant").expect("shipped").text
    );
}

/// The digest of each shipped template the last time someone edited it. When a
/// template changes, this stays the old digest, which must then be in the
/// prompt's retired list: the next edit cannot strand an install. After adding
/// the retired digest, replace the pin with the new current digest.
const PINNED: [(&str, &str); 4] = [
    (
        "assistant",
        "8d275b5cff8a184a9e4f1782637fcd9b65b1360724de43df73dd38722438cd1b",
    ),
    (
        "worker",
        "d9a7bb2a42b8245b45d85b172eb659138329186079b7d4bd2303a202e48df9fa",
    ),
    (
        "reviewer",
        "c187a5267112fc4148487499f64ef7ac444e10bce3a0a2a901bd38daf2ef0488",
    ),
    (
        "backup",
        "40180bf431489a9f95b6e0ff762b8a03cf54b8477cbb44f67ee0884f0961eefa",
    ),
];

#[test]
fn a_shipped_templates_previous_digest_is_retired() {
    for (id, pinned) in PINNED {
        let prompt = shipped_prompt(id).expect("shipped");
        let current = digest(prompt.text.as_bytes());
        assert!(
            pinned == current || prompt.old.contains(&pinned),
            "`{id}` changed (now {current}, pinned {pinned}): add {pinned} to its retired list, keep the old text under data/templates/history/, then pin {current}"
        );
    }
}

#[test]
fn the_loader_drops_the_credit_comment_and_the_file_keeps_it() {
    let temp = dir();
    let home = TempDir::new().expect("home");
    for prompt in shipped() {
        let words = PromptRef::Prompt(prompt.id.to_owned())
            .read(temp.path(), home.path())
            .expect("reads");
        assert!(!words.contains("<!--") && !words.contains("-->"), "{words}");
        assert!(!words.contains("eliasstravik"), "{}", prompt.id);
        assert!(!words.trim().is_empty());
        let on_disk = std::fs::read_to_string(path_of(temp.path(), prompt.id)).expect("file");
        assert!(on_disk.starts_with("<!--"), "the file keeps its credit");
    }
    assert_eq!(strip_leading_comment("<!-- a\nb -->\n\nhello"), "hello");
    assert_eq!(
        strip_leading_comment("plain <!-- x -->"),
        "plain <!-- x -->"
    );
    assert_eq!(strip_leading_comment("<!-- open"), "<!-- open");
}

/// The coordinator's long wording is retired, upgrades, and the shipped body
/// names no other product and states the verbs the rewrite must keep.
#[test]
fn the_condensed_coordinator_replaces_the_long_one() {
    let shipped = shipped_prompt("assistant").expect("shipped");
    assert_eq!(
        digest(ASSISTANT_M11_LONG.as_bytes()),
        ASSISTANT_M11_LONG_DIGEST
    );
    assert!(shipped.old.contains(&ASSISTANT_M11_LONG_DIGEST));
    let body = strip_leading_comment(shipped.text);
    assert!(!body.contains("Shepherdr"), "{body}");
    assert!(!body.contains("shepherdr"), "{body}");
    for needed in ["shprd settings set", "never approve, push, merge"] {
        assert!(body.contains(needed), "the brief must say {needed:?}");
    }
    let temp = dir();
    std::fs::write(path_of(temp.path(), "assistant"), ASSISTANT_M11_LONG).expect("old install");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

/// The worker's long wording is retired and upgrades; the shipped body names no
/// other product and keeps the rules the rewrite must keep.
#[test]
fn the_condensed_worker_replaces_the_long_one() {
    let shipped = shipped_prompt("worker").expect("shipped");
    assert_eq!(digest(WORKER_M11_LONG.as_bytes()), WORKER_M11_LONG_DIGEST);
    assert!(shipped.old.contains(&WORKER_M11_LONG_DIGEST));
    let body = strip_leading_comment(shipped.text);
    assert!(!body.to_lowercase().contains("shepherdr"), "{body}");
    assert!(!body.contains("herdr-task"), "{body}");
    for needed in [
        "shprd task status",
        "`Asking the person` section",
        "Never push",
        "pass every gate you ran as `--check",
        "`.shprd/proof/`",
        "`--proof <path>`",
        "not a limit",
        "wire it end to end",
        "Reviewing is the engine's job",
        "shprd agent report",
    ] {
        assert!(body.contains(needed), "the worker must say {needed:?}");
    }
    let temp = dir();
    std::fs::write(path_of(temp.path(), "worker"), WORKER_M11_LONG).expect("old install");
    let installed = ensure(temp.path(), "worker").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

/// The reviewer's long wording is retired and upgrades; the shipped body names
/// no other product and keeps the instructions the findings file depends on.
#[test]
fn the_condensed_reviewer_replaces_the_long_one() {
    let shipped = shipped_prompt("reviewer").expect("shipped");
    assert_eq!(
        digest(REVIEWER_M11_LONG.as_bytes()),
        REVIEWER_M11_LONG_DIGEST
    );
    assert!(shipped.old.contains(&REVIEWER_M11_LONG_DIGEST));
    let body = strip_leading_comment(shipped.text);
    assert!(!body.to_lowercase().contains("shepherdr"), "{body}");
    for needed in [
        "Never commit or push",
        "disposable copy",
        "needs proof",
        "pre_existing",
        "ARE the gate evidence",
        "`answer: unanswered`",
        "`critical` and `major`",
        "named in a finding",
        "never aim for an empty array",
        "`findings.json`",
        "degraded review",
        "Run no `shprd` command",
    ] {
        assert!(body.contains(needed), "the reviewer must say {needed:?}");
    }
    let temp = dir();
    std::fs::write(path_of(temp.path(), "reviewer"), REVIEWER_M11_LONG).expect("old install");
    let installed = ensure(temp.path(), "reviewer").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

/// The scope-limit wordings are retired and upgrade: the worker is told the
/// declared paths are a hint and to wire the change end to end, and the reviewer
/// judges whether each change serves the task.
#[test]
fn the_scope_limit_wordings_upgrade_to_the_hint() {
    for (id, old, old_digest) in [
        ("worker", WORKER_M11_SCOPE, WORKER_M11_SCOPE_DIGEST),
        ("reviewer", REVIEWER_M11_SCOPE, REVIEWER_M11_SCOPE_DIGEST),
    ] {
        let shipped = shipped_prompt(id).expect("shipped");
        assert_eq!(digest(old.as_bytes()), old_digest, "{id}");
        assert!(shipped.old.contains(&old_digest), "{id}");
        let body = strip_leading_comment(shipped.text);
        assert!(!body.contains("stay within"), "{id}: {body}");
        assert!(!body.contains("and the scope:"), "{id}: {body}");
        let temp = dir();
        std::fs::write(path_of(temp.path(), id), old).expect("old install");
        let installed = ensure(temp.path(), id).expect("the upgrade runs");
        assert_eq!(installed.change, Change::Upgraded, "{id}: {installed:?}");
    }
    let assistant = strip_leading_comment(shipped_prompt("assistant").expect("shipped").text);
    assert!(!assistant.contains("task widen"), "{assistant}");
    assert!(assistant.contains("`--scope` is optional"), "{assistant}");
    assert_eq!(
        digest(ASSISTANT_M11_SCOPE.as_bytes()),
        ASSISTANT_M11_SCOPE_DIGEST
    );
    let temp = dir();
    std::fs::write(path_of(temp.path(), "assistant"), ASSISTANT_M11_SCOPE).expect("old install");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
    let reviewer = strip_leading_comment(shipped_prompt("reviewer").expect("shipped").text);
    assert!(
        reviewer.contains("whether each change serves the task"),
        "{reviewer}"
    );
}

/// The coordinator settles operational cards itself, and an install of the
/// wording before that upgrades.
#[test]
fn the_coordinator_settles_operational_cards_itself() {
    let assistant = strip_leading_comment(shipped_prompt("assistant").expect("shipped").text);
    assert!(
        assistant.contains("Everything operational is yours"),
        "{assistant}"
    );
    assert!(
        assistant.contains("tell the person in one line what you chose"),
        "{assistant}"
    );
    assert_eq!(
        digest(ASSISTANT_M11_ASK_PERSON.as_bytes()),
        ASSISTANT_M11_ASK_PERSON_DIGEST
    );
    let temp = dir();
    std::fs::write(path_of(temp.path(), "assistant"), ASSISTANT_M11_ASK_PERSON).expect("old");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

/// Every shipped body (credit comment stripped) names no other product.
#[test]
fn no_shipped_body_names_another_product() {
    for prompt in shipped() {
        let body = prompt.text.split("-->").nth(1).unwrap_or(prompt.text);
        assert!(!body.contains("Shepherdr"), "{}", prompt.id);
    }
}

#[test]
fn the_backup_m11_long_digest_is_the_listed_one() {
    let backup = shipped_prompt("backup").expect("shipped");
    assert_eq!(digest(BACKUP_M11_LONG.as_bytes()), BACKUP_M11_LONG_DIGEST);
    assert!(backup.old.contains(&BACKUP_M11_LONG_DIGEST));
    assert!(
        !backup.text.contains("put the proof path")
            && !backup.text.contains("say where it is in your summary")
    );
}

/// A choice the worker disclosed is a decision to confirm, not a finding, and
/// the retired wording upgrades.
#[test]
fn the_reviewer_keeps_disclosed_decisions_apart_from_findings() {
    let shipped = shipped_prompt("reviewer").expect("shipped");
    assert_eq!(
        digest(REVIEWER_M11_PRE_DECISIONS.as_bytes()),
        REVIEWER_M11_PRE_DECISIONS_DIGEST
    );
    assert!(shipped.old.contains(&REVIEWER_M11_PRE_DECISIONS_DIGEST));
    let body = strip_leading_comment(shipped.text);
    assert!(body.contains("not a defect by itself"), "{body}");
    assert!(body.contains("`decisions`"), "{body}");
    let temp = dir();
    std::fs::write(path_of(temp.path(), "reviewer"), REVIEWER_M11_PRE_DECISIONS).expect("old");
    let installed = ensure(temp.path(), "reviewer").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

/// The reviewer blocks only on a defect in the diff or an unmet criterion of
/// the task, and the retired wording upgrades.
#[test]
fn the_reviewer_blocks_only_on_code_defects_and_the_tasks_criteria() {
    let shipped = shipped_prompt("reviewer").expect("shipped");
    assert_eq!(
        digest(REVIEWER_M11_PRE_BLOCKING.as_bytes()),
        REVIEWER_M11_PRE_BLOCKING_DIGEST
    );
    assert!(shipped.old.contains(&REVIEWER_M11_PRE_BLOCKING_DIGEST));
    let body = strip_leading_comment(shipped.text);
    assert!(body.contains("how the worker operates"), "{body}");
    assert!(body.contains("merge base with origin"), "{body}");
    let temp = dir();
    std::fs::write(path_of(temp.path(), "reviewer"), REVIEWER_M11_PRE_BLOCKING).expect("old");
    let installed = ensure(temp.path(), "reviewer").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

/// The worker bans real data in proofs and phrases asks as board actions; the
/// coordinator names board buttons and checks for a moved base. The retired
/// wordings upgrade.
#[test]
fn worker_and_coordinator_wordings_are_current_and_retired_ones_upgrade() {
    let worker = shipped_prompt("worker").expect("shipped").text;
    assert!(worker.contains("never run the work against real or shared data"));
    assert!(worker.contains("never phrase one as the person running a command"));
    assert!(worker.contains("UI proof:"));
    assert!(worker.contains("by their literal path"));
    let assistant = shipped_prompt("assistant").expect("shipped").text;
    assert!(!assistant.contains("they never type a command here"));
    assert!(assistant.contains("agent propose"));
    assert!(!assistant.contains("propose sync"));
    assert!(assistant.contains("brought onto the current base by shprd itself"));
    for (id, old, old_digest) in [
        (
            "worker",
            WORKER_M11_PRE_REAL_DATA,
            WORKER_M11_PRE_REAL_DATA_DIGEST,
        ),
        (
            "worker",
            WORKER_M11_PRE_PROOF_UI,
            WORKER_M11_PRE_PROOF_UI_DIGEST,
        ),
        (
            "worker",
            WORKER_M13_PRE_PRIVATE_EXEC,
            WORKER_M13_PRE_PRIVATE_EXEC_DIGEST,
        ),
        (
            "assistant",
            ASSISTANT_M11_PRE_BOARD_BUTTONS,
            ASSISTANT_M11_PRE_BOARD_BUTTONS_DIGEST,
        ),
        (
            "assistant",
            ASSISTANT_M12_PRE_GIT_FLOW,
            ASSISTANT_M12_PRE_GIT_FLOW_DIGEST,
        ),
    ] {
        assert_eq!(digest(old.as_bytes()), old_digest);
        let temp = dir();
        std::fs::write(path_of(temp.path(), id), old).expect("old");
        let installed = ensure(temp.path(), id).expect("the upgrade runs");
        assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
    }
}

#[test]
fn the_m14_pre_neutral_digests_are_the_listed_ones() {
    for (id, text, listed) in [
        (
            "worker",
            WORKER_M14_PRE_NEUTRAL,
            WORKER_M14_PRE_NEUTRAL_DIGEST,
        ),
        (
            "assistant",
            ASSISTANT_M14_PRE_NEUTRAL,
            ASSISTANT_M14_PRE_NEUTRAL_DIGEST,
        ),
        (
            "reviewer",
            REVIEWER_M14_PRE_NEUTRAL,
            REVIEWER_M14_PRE_NEUTRAL_DIGEST,
        ),
        (
            "reviewer",
            REVIEWER_M14_PRE_COPY,
            REVIEWER_M14_PRE_COPY_DIGEST,
        ),
    ] {
        assert_eq!(digest(text.as_bytes()), listed, "{id}");
        let prompt = shipped_prompt(id).expect("shipped");
        assert!(prompt.old.contains(&listed), "{id}'s retired list has it");
    }
}

/// Words that belong to developing shprd itself, never to a user's project.
const DEV_TERMS: &[&str] = &[
    "cargo",
    "clippy",
    "rustup",
    "crate",
    "HERDR_",
    "HC_",
    "shprd exec",
    "private window",
    "/private/tmp",
    "claude-501",
    "SHP-",
    "integration/m",
    "AGENTS.md",
    "bin/sync-shared",
];

#[test]
fn no_shipped_template_carries_a_shprd_development_term() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/templates");
    let mut hits = Vec::new();
    let mut seen = 0;
    for entry in std::fs::read_dir(&dir).expect("the templates dir") {
        let path = entry.expect("an entry").path();
        if !path.is_file() {
            continue;
        }
        seen += 1;
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let text = std::fs::read_to_string(&path).expect("a template");
        for (n, line) in text.lines().enumerate() {
            for term in DEV_TERMS {
                if line.contains(term) {
                    hits.push(format!("{name}:{}: `{term}` in: {line}", n + 1));
                }
            }
        }
    }
    assert!(seen >= 4, "the scan found the templates ({seen})");
    assert!(
        hits.is_empty(),
        "shprd-development terms in shipped templates:\n{}",
        hits.join("\n")
    );
}

/// SHP-25: the tasks-for-everything coordinator wording is retired and upgrades.
#[test]
fn the_pre_direct_help_coordinator_words_are_retired_and_upgrade() {
    let shipped = shipped_prompt("assistant").expect("shipped");
    assert_eq!(
        digest(ASSISTANT_M14_PRE_DIRECT_HELP.as_bytes()),
        ASSISTANT_M14_PRE_DIRECT_HELP_DIGEST
    );
    assert!(shipped.old.contains(&ASSISTANT_M14_PRE_DIRECT_HELP_DIGEST));
    assert!(ASSISTANT_M14_PRE_DIRECT_HELP != shipped.text);
    let temp = dir();
    std::fs::create_dir_all(temp.path()).expect("dir");
    std::fs::write(
        temp.path().join("assistant.md"),
        ASSISTANT_M14_PRE_DIRECT_HELP,
    )
    .expect("an old install");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

#[test]
fn the_worker_before_engine_checks_is_upgraded() {
    assert_eq!(
        digest(WORKER_M14_PRE_ENGINE_CHECKS.as_bytes()),
        WORKER_M14_PRE_ENGINE_CHECKS_DIGEST
    );
    let temp = dir();
    std::fs::write(path_of(temp.path(), "worker"), WORKER_M14_PRE_ENGINE_CHECKS).expect("old");
    let installed = ensure(temp.path(), "worker").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

#[test]
fn the_worker_before_self_review_is_upgraded_and_the_new_words_ask_for_it() {
    assert_eq!(
        digest(WORKER_M14_PRE_SELF_REVIEW.as_bytes()),
        WORKER_M14_PRE_SELF_REVIEW_DIGEST
    );
    let shipped = shipped_prompt("worker").expect("shipped");
    assert!(shipped.old.contains(&WORKER_M14_PRE_SELF_REVIEW_DIGEST));
    for needle in [
        "review your own full diff against the task's acceptance",
        "Must fix line",
        "Fix every finding at or above that line",
        "adds no step for the person",
    ] {
        assert!(shipped.text.contains(needle), "worker lacks {needle:?}");
    }
    let temp = dir();
    std::fs::write(path_of(temp.path(), "worker"), WORKER_M14_PRE_SELF_REVIEW).expect("old");
    let installed = ensure(temp.path(), "worker").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

/// SHP-29: the never-do-it-yourself, always-start coordinator wording is retired and upgrades.
#[test]
fn the_pre_start_split_coordinator_words_are_retired_and_upgrade() {
    let shipped = shipped_prompt("assistant").expect("shipped");
    assert_eq!(
        digest(ASSISTANT_M14_PRE_START_SPLIT.as_bytes()),
        ASSISTANT_M14_PRE_START_SPLIT_DIGEST
    );
    assert!(shipped.old.contains(&ASSISTANT_M14_PRE_START_SPLIT_DIGEST));
    assert!(ASSISTANT_M14_PRE_START_SPLIT != shipped.text);
    let temp = dir();
    std::fs::create_dir_all(temp.path()).expect("dir");
    std::fs::write(
        temp.path().join("assistant.md"),
        ASSISTANT_M14_PRE_START_SPLIT,
    )
    .expect("an old install");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

/// SHP-29: the coordinator does a plain ask itself, turns described work into
/// tasks, queues unless told to start, and says which it did.
#[test]
fn the_coordinator_prompt_does_plain_asks_and_splits_queue_from_start() {
    let text = shipped_prompt("assistant").expect("shipped").text;
    for needed in [
        "plainly ask you to make the change yourself",
        "A task you add starts by default",
        "\"queue it\"",
        "\"don't start yet\"",
        "`--queue`",
        "`shprd agent task start <ID>`",
        "say which in your one-line reply",
        "Never start a task the person asked you to queue",
    ] {
        assert!(
            text.contains(needed),
            "the coordinator prompt lacks {needed:?}"
        );
    }
    assert!(
        !text.contains("You never write product code, tests or docs yourself"),
        "the old never-do-it-yourself line is gone"
    );
}

/// SHP-35: the coordinator wording before research and chat tasks is retired and upgrades.
#[test]
fn the_pre_modes_coordinator_words_are_retired_and_upgrade() {
    let shipped = shipped_prompt("assistant").expect("shipped");
    assert_eq!(
        digest(ASSISTANT_M14_PRE_MODES.as_bytes()),
        ASSISTANT_M14_PRE_MODES_DIGEST
    );
    assert!(shipped.old.contains(&ASSISTANT_M14_PRE_MODES_DIGEST));
    assert!(ASSISTANT_M14_PRE_MODES != shipped.text);
    let temp = dir();
    std::fs::create_dir_all(temp.path()).expect("dir");
    std::fs::write(temp.path().join("assistant.md"), ASSISTANT_M14_PRE_MODES)
        .expect("an old install");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

/// SHP-37: the wording that only queued a task by default is retired and upgrades.
#[test]
fn the_queue_by_default_coordinator_words_are_retired_and_upgrade() {
    let shipped = shipped_prompt("assistant").expect("shipped");
    assert_eq!(
        digest(ASSISTANT_M14_PRE_START_DEFAULT.as_bytes()),
        ASSISTANT_M14_PRE_START_DEFAULT_DIGEST
    );
    assert!(
        shipped
            .old
            .contains(&ASSISTANT_M14_PRE_START_DEFAULT_DIGEST)
    );
    assert!(ASSISTANT_M14_PRE_START_DEFAULT != shipped.text);
    let temp = dir();
    std::fs::create_dir_all(temp.path()).expect("dir");
    std::fs::write(
        temp.path().join("assistant.md"),
        ASSISTANT_M14_PRE_START_DEFAULT,
    )
    .expect("an old install");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

/// SHP-38: the wording before documents became the coordinator's own work is retired.
#[test]
fn the_pre_documents_coordinator_words_are_retired_and_upgrade() {
    let shipped = shipped_prompt("assistant").expect("shipped");
    assert_eq!(
        digest(ASSISTANT_M14_PRE_DOCUMENTS.as_bytes()),
        ASSISTANT_M14_PRE_DOCUMENTS_DIGEST
    );
    assert!(shipped.old.contains(&ASSISTANT_M14_PRE_DOCUMENTS_DIGEST));
    assert!(ASSISTANT_M14_PRE_DOCUMENTS != shipped.text);
    let temp = dir();
    std::fs::create_dir_all(temp.path()).expect("dir");
    std::fs::write(
        temp.path().join("assistant.md"),
        ASSISTANT_M14_PRE_DOCUMENTS,
    )
    .expect("an old install");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

/// SHP-38: documents the person asks for are the coordinator's own work.
#[test]
fn the_coordinator_writes_requested_documents_itself() {
    let text = shipped_prompt("assistant").expect("shipped").text;
    for needed in [
        "**Documents the person asks for**",
        "a progress report, a work log entry",
        "write them directly in the person's checkout, or where the person says",
        "No task, no worker, no review.",
        "ask in chat before you write it, and never make a number up",
        "\"add a login page\" or \"update the install guide\" goes to workers",
    ] {
        assert!(text.contains(needed), "the brief must say {needed:?}");
    }
}

/// SHP-35: the coordinator says when to use research and chat tasks.
#[test]
fn the_coordinator_prompt_says_when_to_use_research_and_chat() {
    let text = shipped_prompt("assistant").expect("shipped").text;
    for needed in [
        "`--research`",
        "\"look into X\"",
        "reports findings without changing the repository",
        "`--chat`",
        "\"let's think it through\"",
        "The worker only talks with the person",
        "Never use either for work that should end in a change",
    ] {
        assert!(
            text.contains(needed),
            "the coordinator prompt lacks {needed:?}"
        );
    }
}

/// SHP-40: a moved base is shprd's to handle; the coordinator proposes no sync.
#[test]
fn the_pre_auto_sync_coordinator_words_are_retired_and_upgrade() {
    let shipped = shipped_prompt("assistant").expect("shipped");
    assert_eq!(
        digest(ASSISTANT_M14_PRE_AUTO_SYNC.as_bytes()),
        ASSISTANT_M14_PRE_AUTO_SYNC_DIGEST
    );
    assert!(shipped.old.contains(&ASSISTANT_M14_PRE_AUTO_SYNC_DIGEST));
    assert!(ASSISTANT_M14_PRE_AUTO_SYNC.contains("propose sync"));
    assert!(!shipped.text.contains("propose sync"));
    let temp = dir();
    std::fs::create_dir_all(temp.path()).expect("dir");
    std::fs::write(
        temp.path().join("assistant.md"),
        ASSISTANT_M14_PRE_AUTO_SYNC,
    )
    .expect("an old install");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

/// SHP-50: a task whose rounds are spent has Accept anyway on its row; the
/// coordinator raises no override proposal for it.
#[test]
fn the_pre_accept_anyway_coordinator_words_are_retired_and_upgrade() {
    let shipped = shipped_prompt("assistant").expect("shipped");
    assert_eq!(
        digest(ASSISTANT_M14_PRE_ACCEPT_ANYWAY.as_bytes()),
        ASSISTANT_M14_PRE_ACCEPT_ANYWAY_DIGEST
    );
    assert!(
        shipped
            .old
            .contains(&ASSISTANT_M14_PRE_ACCEPT_ANYWAY_DIGEST)
    );
    assert!(shipped.text.contains("take it as it is"));
    assert!(shipped.text.contains("Never raise an override proposal"));
    let temp = dir();
    std::fs::create_dir_all(temp.path()).expect("dir");
    std::fs::write(
        temp.path().join("assistant.md"),
        ASSISTANT_M14_PRE_ACCEPT_ANYWAY,
    )
    .expect("an old install");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

/// SHP-52: a failed review always goes back; only a stalled task is the
/// coordinator's, and it answers it itself.
#[test]
fn the_pre_stall_guard_coordinator_words_are_retired_and_upgrade() {
    let shipped = shipped_prompt("assistant").expect("shipped");
    assert_eq!(
        digest(ASSISTANT_M14_PRE_STALL_GUARD.as_bytes()),
        ASSISTANT_M14_PRE_STALL_GUARD_DIGEST
    );
    assert!(shipped.old.contains(&ASSISTANT_M14_PRE_STALL_GUARD_DIGEST));
    assert!(shipped.text.contains("rounds the engine allows were spent"));
    assert!(shipped.text.contains("only what you chose"));
    let temp = dir();
    std::fs::create_dir_all(temp.path()).expect("dir");
    std::fs::write(
        temp.path().join("assistant.md"),
        ASSISTANT_M14_PRE_STALL_GUARD,
    )
    .expect("an old install");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

/// SHP-15: a coordinator never hands the person a terminal command. A refused
/// step is redone with its own verbs or becomes a card with a button.
#[test]
fn the_coordinator_prompt_never_hands_the_person_a_command() {
    let shipped = shipped_prompt("assistant").expect("shipped");
    assert_eq!(
        digest(ASSISTANT_M14_PRE_NO_COMMANDS.as_bytes()),
        ASSISTANT_M14_PRE_NO_COMMANDS_DIGEST
    );
    assert!(shipped.old.contains(&ASSISTANT_M14_PRE_NO_COMMANDS_DIGEST));
    assert!(
        shipped
            .text
            .contains("Never tell the person to run a command in a terminal")
    );
    assert!(shipped.text.contains("--as orchestrator"));
    assert!(shipped.text.contains("shprd agent propose <verb>"));
    assert!(
        shipped
            .text
            .contains("only actions are board buttons and approving the run's pull request")
    );
    // The rule itself names the forbidden act, so it is the one thing set aside.
    let text = shipped
        .text
        .to_lowercase()
        .replace("never tell the person to run", "");
    for phrase in TERMINAL_COMMAND_PHRASES {
        assert!(
            !text.contains(phrase),
            "the coordinator prompt tells the person to run a command: {phrase:?}"
        );
    }
    let temp = dir();
    std::fs::create_dir_all(temp.path()).expect("dir");
    std::fs::write(
        temp.path().join("assistant.md"),
        ASSISTANT_M14_PRE_NO_COMMANDS,
    )
    .expect("an old install");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
}

/// Wording that hands the person a shell command; no coordinator prompt may
/// carry any of it, and the shipped-text test fails when one does.
const TERMINAL_COMMAND_PHRASES: &[&str] = &[
    "ask the person to run",
    "tell the person to run",
    "ask the maintainer to run",
    "the maintainer runs",
    "the person runs `",
    "in their own terminal",
    "run it in a terminal",
    "run this in a terminal",
    "in their terminal",
];

/// SHP-26: a worker's question goes to the coordinator first, and a permission
/// for a destructive or out-of-worktree action still goes to the person. The
/// old "never answer a plan in the worker's place" rule is replaced by it.
#[test]
fn the_prompts_say_a_workers_question_goes_to_the_coordinator_first() {
    assert_eq!(
        digest(ASSISTANT_M14_PRE_COORDINATOR_ASKS.as_bytes()),
        ASSISTANT_M14_PRE_COORDINATOR_ASKS_DIGEST
    );
    assert_eq!(
        digest(WORKER_M14_PRE_COORDINATOR_ASKS.as_bytes()),
        WORKER_M14_PRE_COORDINATOR_ASKS_DIGEST
    );
    let assistant = shipped_prompt("assistant").expect("shipped");
    assert!(
        assistant
            .old
            .contains(&ASSISTANT_M14_PRE_COORDINATOR_ASKS_DIGEST)
    );
    for needle in [
        "shprd agent answer --task <ID>",
        "--escalate",
        "product direction, money, credentials, or anything irreversible",
        "A permission prompt for a destructive or out-of-worktree action never comes to you",
    ] {
        assert!(
            assistant.text.contains(needle),
            "the coordinator lacks {needle:?}"
        );
    }
    assert!(
        !assistant
            .text
            .contains("never answer a permission or a plan in the worker's place"),
        "the old rule is replaced"
    );
    let worker = shipped_prompt("worker").expect("shipped");
    assert!(worker.old.contains(&WORKER_M14_PRE_COORDINATOR_ASKS_DIGEST));
    for needle in [
        "Your question goes to the coordinator first",
        "permission prompts for a destructive or out-of-worktree action always go to the person",
    ] {
        assert!(worker.text.contains(needle), "the worker lacks {needle:?}");
    }
    for (role, old) in [
        ("assistant", ASSISTANT_M14_PRE_COORDINATOR_ASKS),
        ("worker", WORKER_M14_PRE_COORDINATOR_ASKS),
    ] {
        let temp = dir();
        std::fs::write(path_of(temp.path(), role), old).expect("an old install");
        let installed = ensure(temp.path(), role).expect("the upgrade runs");
        assert_eq!(installed.change, Change::Upgraded, "{role}: {installed:?}");
    }
}

/// SHP-18: each human-only refusal code maps to a line naming its button.
#[test]
fn the_coordinator_prompt_maps_each_needs_person_code_to_a_button() {
    let shipped = shipped_prompt("assistant").expect("shipped");
    assert_eq!(
        digest(ASSISTANT_M14_PRE_NEEDS_PERSON.as_bytes()),
        ASSISTANT_M14_PRE_NEEDS_PERSON_DIGEST
    );
    assert!(shipped.old.contains(&ASSISTANT_M14_PRE_NEEDS_PERSON_DIGEST));
    for code in [
        "approve", "drop", "override", "readmit", "abandon", "settings", "confirm",
    ] {
        assert!(
            shipped.text.contains(&format!("`needs_person.{code}`")),
            "{code}"
        );
    }
    assert!(
        shipped
            .text
            .contains("waiting for GitHub checks, it lands by itself")
    );
    assert_eq!(
        digest(ASSISTANT_M14_PRE_APPROVE_MERGE.as_bytes()),
        ASSISTANT_M14_PRE_APPROVE_MERGE_DIGEST
    );
    assert!(
        shipped
            .old
            .contains(&ASSISTANT_M14_PRE_APPROVE_MERGE_DIGEST)
    );
    assert!(
        shipped
            .text
            .contains("press Approve & merge on the run's pull request row")
    );
    let temp = dir();
    std::fs::create_dir_all(temp.path()).expect("dir");
    std::fs::write(
        temp.path().join("assistant.md"),
        ASSISTANT_M14_PRE_NEEDS_PERSON,
    )
    .expect("an old install");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
    assert_eq!(
        digest(ASSISTANT_M14_PRE_PROMPT_AUDIT.as_bytes()),
        ASSISTANT_M14_PRE_PROMPT_AUDIT_DIGEST
    );
    assert!(shipped.old.contains(&ASSISTANT_M14_PRE_PROMPT_AUDIT_DIGEST));
    std::fs::write(
        temp.path().join("assistant.md"),
        ASSISTANT_M14_PRE_PROMPT_AUDIT,
    )
    .expect("an old install");
    let installed = ensure(temp.path(), "assistant").expect("the upgrade runs");
    assert_eq!(installed.change, Change::Upgraded, "{installed:?}");
    assert!(
        std::fs::read_to_string(temp.path().join("assistant.md"))
            .expect("read")
            .contains("shprd agent answer --task <ID> --ask <card id>")
    );
}
