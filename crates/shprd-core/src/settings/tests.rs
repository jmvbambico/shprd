//! The settings model's tests: layers, sources, refusals and the file on disk.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use tempfile::TempDir;

use super::*;

/// A temp home directory.
fn home() -> TempDir {
    TempDir::new().expect("a temp home")
}

/// The layer a `[tasks]`/`[review]` snippet makes, as the person's defaults.
fn you(text: &str) -> File {
    File::parse(text).expect("the test settings parse")
}

/// The value one key resolves to, as a settings line prints it.
fn shown(resolved: &Resolved, key: &str) -> String {
    let key = Key::parse(key).expect("the key parses");
    resolved
        .get(&key)
        .map(|sourced| sourced.value.display())
        .unwrap_or_else(|| "(unset)".to_owned())
}

/// The layer one key resolves from.
fn source_of(resolved: &Resolved, key: &str) -> Option<Source> {
    let key = Key::parse(key).expect("the key parses");
    resolved.source_of(&key)
}

#[test]
fn an_empty_file_resolves_to_the_built_in_values() {
    let resolved = resolve(&File::default(), &Request::default());
    assert_eq!(shown(&resolved, "tasks.max_running"), "4");
    assert_eq!(shown(&resolved, "tasks.review_rounds"), "6");
    assert_eq!(shown(&resolved, "tasks.must_fix"), "\"major\"");
    assert_eq!(shown(&resolved, "tasks.archive_after"), "14");
    assert_eq!(shown(&resolved, "tasks.archive_namespace"), "\"shprd/\"");
    assert_eq!(shown(&resolved, "tasks.tick_secs"), "15");
    assert_eq!(shown(&resolved, "tasks.news_settle_secs"), "5");
    assert_eq!(shown(&resolved, "tasks.proof"), "true");
    assert_eq!(shown(&resolved, "tasks.worktrees"), "true");
    assert_eq!(shown(&resolved, "tasks.base"), "\"\"");
    assert_eq!(shown(&resolved, "tasks.branch"), "\"{run}/{task}\"");
    assert_eq!(shown(&resolved, "review.cross_vendor"), "true");
    assert_eq!(shown(&resolved, "host"), "\"auto\"");
    assert_eq!(
        source_of(&resolved, "tasks.must_fix"),
        Some(Source::BuiltIn),
        "a value nobody set is built in"
    );
    for key in ["tasks.must_fix", "tasks.max_running", "review.cross_vendor"] {
        assert_eq!(source_of(&resolved, key), Some(Source::BuiltIn), "{key}");
    }
}

#[test]
fn the_built_in_workflow_values_are_the_old_config_defaults() {
    // Folding the old keys in must not move a value: the settings model's
    // defaults are the config types' own defaults.
    let config = Config::default();
    let tasks = resolve(&File::default(), &Request::default()).tasks();
    assert_eq!(tasks.review_rounds, config.review.rounds);
    assert_eq!(tasks.must_fix, config.review.must_fix);
    assert_eq!(tasks.max_running, config.tick.max_running);
    assert_eq!(tasks.archive_after, config.janitor.archive_days);
    assert_eq!(tasks.archive_namespace, config.janitor.namespace);
    assert_eq!(tasks.tick_secs, config.tick.interval_secs);
    assert!(tasks.proof && tasks.worktrees);
}

#[test]
fn the_three_built_in_roles_are_the_first_rows() {
    let resolved = resolve(&File::default(), &Request::default());
    assert_eq!(
        resolved.order(),
        ["coordinator", "worker", "reviewer"],
        "the three built-ins, in their own order"
    );
    let coordinator = resolved.role("coordinator").expect("the coordinator");
    assert_eq!(coordinator.label(), "Orchestrator");
    assert_eq!(coordinator.kind.value, RoleKind::Coordinator);
    assert_eq!(coordinator.prompt.value, "prompt:assistant");
    let reviewer = resolved.role("reviewer").expect("the reviewer");
    assert_eq!(reviewer.kind.value, RoleKind::Reviewer);
    assert!(reviewer.readonly.value, "the reviewer only reads");
    assert!(reviewer.may_review());
    assert!(!resolved.role("worker").expect("the worker").may_review());
    // A built-in role ships with its identity and no pick at all.
    assert!(
        coordinator.agent.is_none(),
        "no program is chosen by default"
    );
    assert!(coordinator.model.is_none());
    assert!(coordinator.fallback.value.is_empty());
}

#[test]
fn a_custom_role_is_any_id_and_defaults_to_a_helper() {
    let file = you(r#"
        version = 1

        [roles.docs]
        title = "Docs writer"
        about = "Writes and fixes documentation only."
        kind = "worker"
        prompt = "~/.config/shprd/prompts/docs.md"
        agent = "pi"
        model = "anthropic/claude-sonnet-5-5"
        effort = "medium"
        perm = "read-only"
        fallback = ["claude"]
        "#);
    let resolved = resolve(&file, &Request::default());
    assert_eq!(
        resolved.order(),
        ["coordinator", "worker", "reviewer", "docs"],
        "a custom role follows the built-ins unless the order says otherwise"
    );
    let docs = resolved.role("docs").expect("the docs role");
    assert_eq!(docs.label(), "Docs writer");
    assert_eq!(docs.kind.value, RoleKind::Worker);
    assert_eq!(docs.agent.as_ref().map(|a| a.value.as_str()), Some("pi"));
    assert_eq!(
        docs.fallback.value,
        vec!["claude".to_owned()],
        "the fallback list is the role's"
    );
    assert_eq!(docs.prompt.source, Source::You);

    // An id nobody describes still exists as a role, and safely: a helper can
    // neither dispatch nor review.
    let bare = you("[roles.spare]\nagent = \"codex\"\n");
    let resolved = resolve(&bare, &Request::default());
    let spare = resolved.role("spare").expect("the spare role");
    assert_eq!(spare.kind.value, RoleKind::Helper);
    assert_eq!(spare.label(), "spare");
    assert_eq!(spare.prompt.value, "prompt:spare");
    assert!(!spare.may_review());
}

#[test]
fn roles_order_leads_and_every_other_role_follows() {
    let file = you(r#"
        [roles]
        order = ["docs", "coordinator", "worker"]

        [roles.docs]
        kind = "worker"

        [roles.spare]
        kind = "helper"
        "#);
    let resolved = resolve(&file, &Request::default());
    assert_eq!(
        resolved.order(),
        ["docs", "coordinator", "worker", "reviewer", "spare"],
        "the order leads, the built-ins it left out follow, then the rest"
    );
}

#[test]
fn a_task_layer_beats_the_repo_entry_which_beats_you() {
    let file = File::parse(
        r#"
        [tasks]
        must_fix = "minor"

        [repos.mine.tasks]
        must_fix = "critical"
        "#,
    )
    .expect("the file parses");
    let mut task = Layer::new();
    task.set(
        Key::Task(TaskKey::MustFix),
        Value::Text("trivial".to_owned()),
    );

    let all = resolve(
        &file,
        &Request {
            repo: Some("mine"),
            repo_file: None,
            task: Some(&task),
        },
    );
    assert_eq!(shown(&all, "tasks.must_fix"), "\"trivial\"");
    assert_eq!(source_of(&all, "tasks.must_fix"), Some(Source::Task));

    let without_a_task = resolve(
        &file,
        &Request {
            repo: Some("mine"),
            repo_file: None,
            task: None,
        },
    );
    assert_eq!(shown(&without_a_task, "tasks.must_fix"), "\"critical\"");
    assert_eq!(
        source_of(&without_a_task, "tasks.must_fix"),
        Some(Source::RepoEntry)
    );

    let other_repo = resolve(
        &file,
        &Request {
            repo: Some("another"),
            repo_file: None,
            task: None,
        },
    );
    assert_eq!(shown(&other_repo, "tasks.must_fix"), "\"minor\"");
    assert_eq!(source_of(&other_repo, "tasks.must_fix"), Some(Source::You));
}

#[test]
fn the_repos_committed_file_sits_under_you_and_over_the_built_ins() {
    let document = r#"
        version = 1

        [tasks]
        base = "trunk"
        "#;
    let repo_file = parse_repo_committed(document).expect("the repo file parses");
    let resolved = resolve(
        &File::default(),
        &Request {
            repo: None,
            repo_file: Some(&repo_file),
            task: None,
        },
    );
    assert_eq!(shown(&resolved, "tasks.base"), "\"trunk\"");
    assert_eq!(source_of(&resolved, "tasks.base"), Some(Source::RepoFile));

    // The person's own value wins over the repository's file.
    let file = you("[tasks]\nbase = \"mine\"\n");
    let resolved = resolve(
        &file,
        &Request {
            repo: None,
            repo_file: Some(&repo_file),
            task: None,
        },
    );
    assert_eq!(shown(&resolved, "tasks.base"), "\"mine\"");
    assert_eq!(source_of(&resolved, "tasks.base"), Some(Source::You));
}

#[test]
fn every_key_is_reported_even_the_ones_nobody_set() {
    let resolved = resolve(&File::default(), &Request::default());
    let rows = resolved.rows();
    let key = |name: &str| {
        rows.iter()
            .find(|row| row.key == name)
            .unwrap_or_else(|| panic!("`{name}` should be a row: {:?}", rows.len()))
    };
    assert_eq!(key("roles.worker.agent").value, None);
    assert_eq!(key("roles.worker.agent").source, None);
    assert!(key("tasks.must_fix").value.is_some());
    assert_eq!(
        key("roles.order").value,
        Some(Value::List(
            BUILTIN_ROLES.iter().map(|id| (*id).to_owned()).collect()
        ))
    );
    // The rows come in the order a settings page draws them.
    assert_eq!(rows[0].key, "roles.order");
    assert_eq!(rows[1].key, "roles.coordinator.title");
    assert!(rows.iter().any(|row| row.key == "tasks.tick_secs"));
    assert_eq!(
        rows.last().map(|row| row.key.as_str()),
        Some("web.stable"),
        "the web keys are the last rows a settings page draws"
    );
    assert!(rows.iter().any(|row| row.key == "host"));
}

#[test]
fn a_value_equal_to_the_inherited_one_is_not_stored() {
    let home = home();
    let loaded = Loaded::read(home.path(), None).expect("an empty home loads");
    let key = Key::Task(TaskKey::MustFix);
    let stored = loaded
        .write(
            home.path(),
            &Scope::You,
            &key,
            Some(Value::Text("minor".to_owned())),
            None,
        )
        .expect("the write succeeds");
    assert_eq!(stored.outcome, WriteOutcome::Stored);
    assert_eq!(stored.resolved.tasks().must_fix, Severity::Minor);
    let text = std::fs::read_to_string(user_file(home.path())).expect("the file was written");
    assert!(text.contains("must_fix = \"minor\""), "{text}");

    // Setting it back to what the built-in layer says removes it instead.
    let again = Loaded::read(home.path(), None).expect("the file loads");
    let reset = again
        .write(
            home.path(),
            &Scope::You,
            &key,
            Some(Value::Text("major".to_owned())),
            None,
        )
        .expect("the write succeeds");
    assert_eq!(reset.outcome, WriteOutcome::EqualToInherited);
    let text = std::fs::read_to_string(user_file(home.path())).expect("the file is still there");
    assert!(
        !text.contains("must_fix"),
        "the equal value is not stored: {text}"
    );
}

#[test]
fn unset_removes_the_key_and_leaves_the_file_readable() {
    let home = home();
    let loaded = Loaded::read(home.path(), None).expect("an empty home loads");
    let key = Key::Task(TaskKey::MaxRunning);
    loaded
        .write(home.path(), &Scope::You, &key, Some(Value::Number(2)), None)
        .expect("the write succeeds");

    let loaded = Loaded::read(home.path(), None).expect("the file loads");
    let removed = loaded
        .write(home.path(), &Scope::You, &key, None, None)
        .expect("the unset succeeds");
    assert_eq!(removed.outcome, WriteOutcome::Removed);
    assert_eq!(removed.resolved.tasks().max_running, 4);
    let text = std::fs::read_to_string(user_file(home.path())).expect("the file was written");
    assert!(!text.contains("max_running"), "{text}");
    assert!(text.contains("version = 1"), "the file is stamped: {text}");

    let again = Loaded::read(home.path(), None).expect("the file loads");
    let nothing = again
        .write(home.path(), &Scope::You, &key, None, None)
        .expect("the second unset succeeds");
    assert_eq!(nothing.outcome, WriteOutcome::WasUnset);
}

/// Two writers that read the same text serialise on the sidecar lock: the
/// second sees the file the first wrote and is refused rather than silently
/// replacing it. Nothing a writer decided is lost without a message.
#[test]
fn two_writers_at_once_never_lose_a_setting_silently() {
    let home = home();
    let path = user_file(home.path());
    let writes = vec![
        (Key::Task(TaskKey::MaxRunning), Some(Value::Number(2))),
        (
            Key::Task(TaskKey::MustFix),
            Some(Value::Text("minor".to_owned())),
        ),
    ];
    // Both writers read the empty file before either writes, as two verbs do.
    let loaded = Loaded::read(home.path(), None).expect("an empty home loads");
    let handles: Vec<_> = writes
        .into_iter()
        .map(|(key, value)| {
            let loaded = loaded.clone();
            let path_home = home.path().to_path_buf();
            std::thread::spawn(move || loaded.write(&path_home, &Scope::You, &key, value, None))
        })
        .collect();
    let results: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().expect("the writer finishes"))
        .collect();
    let stored = results.iter().filter(|result| result.is_ok()).count();
    assert_eq!(stored, 1, "exactly one writer stores its change");
    let refused = results
        .iter()
        .filter_map(|result| result.as_ref().err())
        .count();
    assert_eq!(refused, 1, "the other is told the file moved: {results:?}");
    // The file is readable and holds the change that was stored.
    let text = std::fs::read_to_string(&path).expect("the file exists");
    File::parse(&text).expect("the file still loads");
    assert!(
        text.contains("max_running") || text.contains("must_fix"),
        "a setting was stored: {text}"
    );
}

#[test]
fn a_file_that_changed_while_it_was_being_edited_is_refused() {
    let home = home();
    let path = user_file(home.path());
    std::fs::create_dir_all(path.parent().expect("the config dir")).expect("the dir");
    std::fs::write(&path, "[tasks]\nmust_fix = \"minor\"\n").expect("the file is written");
    let loaded = Loaded::read(home.path(), None).expect("the file loads");

    // Someone else — the service, an editor — saves the file first.
    let theirs = "[tasks]\nmust_fix = \"critical\"\n";
    std::fs::write(&path, theirs).expect("the file is written again");
    let refused = loaded.write(
        home.path(),
        &Scope::You,
        &Key::Task(TaskKey::MaxRunning),
        Some(Value::Number(2)),
        None,
    );
    match refused {
        Err(SettingsError::Changed { path: named }) => assert_eq!(named, path),
        other => panic!("expected a changed-file refusal, got {other:?}"),
    }
    assert_eq!(
        std::fs::read_to_string(&path).expect("the file is there"),
        theirs,
        "the other writer's file is left exactly as it was"
    );
}

#[test]
fn an_unset_of_a_key_nobody_set_does_not_create_a_file() {
    let home = home();
    let loaded = Loaded::read(home.path(), None).expect("an empty home loads");
    let outcome = loaded
        .write(
            home.path(),
            &Scope::You,
            &Key::Task(TaskKey::MustFix),
            None,
            None,
        )
        .expect("the unset succeeds");
    assert_eq!(outcome.outcome, WriteOutcome::WasUnset);
    assert!(!user_file(home.path()).exists());
}

#[test]
fn a_repo_entry_is_written_under_repos_and_read_back() {
    let home = home();
    let repo = home.path().join("shprd");
    std::fs::create_dir_all(&repo).expect("the repo dir");
    let loaded = Loaded::read(home.path(), Some(&repo)).expect("the empty home loads");
    assert_eq!(loaded.repo.as_deref(), Some("shprd"));
    loaded
        .write(
            home.path(),
            &Scope::Repo("shprd".to_owned()),
            &Key::Task(TaskKey::MustFix),
            Some(Value::Text("critical".to_owned())),
            None,
        )
        .expect("the write succeeds");
    let text = std::fs::read_to_string(user_file(home.path())).expect("the file was written");
    assert!(text.contains("[repos.shprd.tasks]"), "{text}");
    assert!(text.contains("must_fix = \"critical\""), "{text}");

    let loaded = Loaded::read(home.path(), Some(&repo)).expect("the file loads");
    let resolved = loaded.resolve(None);
    assert_eq!(shown(&resolved, "tasks.must_fix"), "\"critical\"");
    assert_eq!(
        source_of(&resolved, "tasks.must_fix"),
        Some(Source::RepoEntry)
    );
}

#[test]
fn a_write_keeps_the_comments_and_keys_it_does_not_own() {
    let home = home();
    let path = user_file(home.path());
    std::fs::create_dir_all(path.parent().expect("the config dir")).expect("the dir");
    std::fs::write(
        &path,
        "# written by hand\n[tasks]\nmerge = \"checks\"\n\n[review]\ncross_vendor = false\n",
    )
    .expect("the file is written");
    let loaded = Loaded::read(home.path(), None).expect("the file loads");
    loaded
        .write(
            home.path(),
            &Scope::You,
            &Key::Task(TaskKey::MaxRunning),
            Some(Value::Number(2)),
            None,
        )
        .expect("the write succeeds");
    let text = std::fs::read_to_string(&path).expect("the file is there");
    assert!(text.contains("# written by hand"), "{text}");
    assert!(text.contains("max_running = 2"), "{text}");
    // A key the verb does not own is left exactly as it was: a settings file is
    // the person's, and a verb only edits what it was asked to edit.
    assert!(text.contains("[review]\ncross_vendor = false"), "{text}");
}

#[test]
fn a_settings_file_that_does_not_parse_is_refused_by_name() {
    let home = home();
    let path = user_file(home.path());
    std::fs::create_dir_all(path.parent().expect("the config dir")).expect("the dir");
    std::fs::write(&path, "[tasks]\nmust_fix = \"sometimes\"\n").expect("the file is written");
    match Loaded::read(home.path(), None) {
        Err(SettingsError::InFile {
            path: named,
            source,
        }) => {
            assert_eq!(named, path);
            let message = source.to_string();
            assert!(message.contains("tasks.must_fix"), "{message}");
            assert!(
                message.contains("critical, major, minor, trivial"),
                "{message}"
            );
        }
        other => panic!("expected a refused file, got {other:?}"),
    }
}

#[test]
fn a_repo_committed_file_may_not_widen_a_guard() {
    let home = home();
    let repo = home.path().join("gated");
    std::fs::create_dir_all(repo.join(".shprd")).expect("the repo dir");
    let path = repo_file(&repo);
    for (document, key) in [
        ("[roles.worker]\nagent = \"codex\"\n", "roles"),
        ("[tasks]\nmust_fix = \"critical\"\n", "tasks.must_fix"),
        ("[tasks]\nmax_running = 10\n", "tasks.max_running"),
        ("[tasks]\ngh_user = \"someone\"\n", "tasks.gh_user"),
        ("[tasks]\nbuild_cache = \"GOCACHE\"\n", "tasks.build_cache"),
        (
            "[tasks]\nworktree_files = \".env\"\n",
            "tasks.worktree_files",
        ),
        ("[review]\ncross_vendor = false\n", "review"),
    ] {
        std::fs::write(&path, document).expect("the file is written");
        match read_repo_file(&repo) {
            Err(SettingsError::InFile {
                path: named,
                source,
            }) => {
                assert_eq!(named, path);
                let message = source.to_string();
                assert!(
                    message.contains(key),
                    "the refusal should name `{key}`, got: {message}"
                );
                assert!(
                    message.contains("cannot widen its own guards"),
                    "the refusal should say why: {message}"
                );
            }
            other => panic!("expected `{document}` to be refused, got {other:?}"),
        }
    }
    // The allow-listed keys load, and only them.
    std::fs::write(
        &path,
        "version = 1\n[tasks]\nbase = \"trunk\"\nbranch = \"task/{n}\"\nstart_notes = \"read AGENTS.md\"\n",
    )
    .expect("the file is written");
    let layer = read_repo_file(&repo).expect("the allow-listed file loads");
    assert_eq!(layer.len(), 3);
    assert_eq!(
        layer.get(&Key::Task(TaskKey::Base)),
        Some(&Value::Text("trunk".to_owned()))
    );
}

#[test]
fn the_old_config_keys_still_load() {
    let home = home();
    let path = user_config(home.path());
    std::fs::create_dir_all(path.parent().expect("the config dir")).expect("the dir");
    std::fs::write(
        &path,
        r#"
        mux = "herdr"

        [land]
        merge = "checks"

        [tick]
        max_running = 2
        interval_secs = 30

        [janitor]
        archive_days = 30
        namespace = "old/"

        [review]
        must_fix = "minor"
        rounds = 3
        "#,
    )
    .expect("the config is written");
    let loaded = Loaded::read(home.path(), None).expect("the old config loads");
    let resolved = loaded.resolve(None);
    let tasks = resolved.tasks();
    assert_eq!(tasks.max_running, 2);
    assert_eq!(tasks.tick_secs, 30);
    assert_eq!(tasks.archive_after, 30);
    assert_eq!(tasks.archive_namespace, "old/");
    assert_eq!(tasks.must_fix, Severity::Minor);
    assert_eq!(tasks.review_rounds, 3);
    assert_eq!(
        source_of(&resolved, "tasks.must_fix"),
        Some(Source::Legacy),
        "an old key is supplied by the old config file, and says so"
    );
    assert_eq!(
        shown(&resolved, "tasks.proof"),
        "true",
        "what it never set stays the default"
    );

    // The settings file sits above the old file: the same key set in both
    // resolves to the settings file's value.
    let settings = user_file(home.path());
    std::fs::write(&settings, "[tasks]\nmax_running = 5\n").expect("the settings are written");
    let loaded = Loaded::read(home.path(), None).expect("both files load");
    let resolved = loaded.resolve(None);
    assert_eq!(resolved.tasks().max_running, 5);
    assert_eq!(
        resolved.tasks().must_fix,
        Severity::Minor,
        "the keys the settings file leaves alone still come from the old file"
    );
}

#[test]
fn the_old_roster_reviewer_is_the_lower_layer_of_the_reviewer_role() {
    // A person who set the reviewer the pre-M9 way keeps that reviewer: the
    // role resolves from the old file, the source says so, and a settings value
    // set on top wins key by key.
    let home = home();
    let path = user_config(home.path());
    std::fs::create_dir_all(path.parent().expect("the config dir")).expect("the dir");
    std::fs::write(
        &path,
        r#"
        [roster]
        reviewer = "codex/gpt-5-codex"

        [roster.effort]
        "codex/gpt-5-codex" = "high"
        "#,
    )
    .expect("the old config is written");

    let loaded = Loaded::read(home.path(), None).expect("the old config loads");
    let resolved = loaded.resolve(None);
    let reviewer = resolved.role("reviewer").expect("the built-in reviewer");
    assert_eq!(
        reviewer.agent.as_ref().map(|a| a.value.as_str()),
        Some("codex")
    );
    assert_eq!(
        reviewer.model.as_ref().map(|m| m.value.as_str()),
        Some("gpt-5-codex")
    );
    assert_eq!(
        reviewer.effort.as_ref().map(|e| e.value.as_str()),
        Some("high")
    );
    assert_eq!(
        source_of(&resolved, "roles.reviewer.agent"),
        Some(Source::Legacy),
        "the reviewer's program comes from the old config file"
    );
    assert_eq!(
        source_of(&resolved, "roles.reviewer.model"),
        Some(Source::Legacy)
    );

    // The settings file sits above the old file, per key: setting the model
    // there keeps the old program and effort.
    let settings = user_file(home.path());
    std::fs::write(&settings, "[roles.reviewer]\nmodel = \"gpt-6\"\n")
        .expect("the settings are written");
    let loaded = Loaded::read(home.path(), None).expect("both files load");
    let resolved = loaded.resolve(None);
    let reviewer = resolved.role("reviewer").expect("the built-in reviewer");
    assert_eq!(
        reviewer.agent.as_ref().map(|a| a.value.as_str()),
        Some("codex"),
        "the program the old file set still applies"
    );
    assert_eq!(
        reviewer.model.as_ref().map(|m| m.value.as_str()),
        Some("gpt-6")
    );
    assert_eq!(
        source_of(&resolved, "roles.reviewer.model"),
        Some(Source::You),
        "the settings file is nearer than the old config file"
    );
    assert_eq!(
        source_of(&resolved, "roles.reviewer.effort"),
        Some(Source::Legacy)
    );
}

#[test]
fn the_legacy_reviewer_stays_first_and_the_agents_lines_are_fallbacks() {
    let home = home();
    let path = user_config(home.path());
    std::fs::create_dir_all(path.parent().expect("the config dir")).expect("the dir");
    std::fs::write(&path, "[roster]\nreviewer = \"codex/gpt-6-luna\"\n").expect("old config");
    std::fs::write(
        user_file(home.path()),
        "[roles.reviewer]\nperm = \"read-only\"\nagents = [\"pi|Command Code/z-ai/glm-5.3-flash|||read-only\"]\n",
    )
    .expect("settings");
    let loaded = Loaded::read(home.path(), None).expect("both load");
    let resolved = loaded.resolve(None);
    let lines = resolved.role("reviewer").expect("reviewer").lines();
    assert_eq!(
        lines[0].agent, "codex",
        "the resolved main reviewer is first"
    );
    assert_eq!(lines[0].model.as_deref(), Some("gpt-6-luna"));
    assert_eq!(lines[1].agent, "pi", "the agents line is only a fallback");
}

#[test]
fn setting_a_key_to_what_the_old_config_resolves_stores_it_in_the_new_layer() {
    let home = home();
    let path = user_config(home.path());
    std::fs::create_dir_all(path.parent().expect("the config dir")).expect("the dir");
    std::fs::write(&path, "[roster]\nreviewer = \"codex/gpt-6-luna\"\n").expect("old config");
    let loaded = Loaded::read(home.path(), None).expect("loads");
    let key = Key::parse("roles.reviewer.agent").expect("key");
    let written = loaded
        .write(
            home.path(),
            &Scope::You,
            &key,
            Some(Value::Text("codex".into())),
            None,
        )
        .expect("written");
    assert_eq!(written.outcome, WriteOutcome::Stored);
    let loaded = Loaded::read(home.path(), None).expect("reloads");
    assert_eq!(
        source_of(&loaded.resolve(None), "roles.reviewer.agent"),
        Some(Source::You)
    );
}

#[test]
fn keys_parse_from_their_names_and_their_old_names() {
    let cases = [
        ("tasks.must_fix", "tasks.must_fix"),
        ("land.gh_user", "tasks.gh_user"),
        ("tick.max_running", "tasks.max_running"),
        ("tick.interval_secs", "tasks.tick_secs"),
        ("janitor.archive_days", "tasks.archive_after"),
        ("janitor.namespace", "tasks.archive_namespace"),
        ("review.must_fix", "tasks.must_fix"),
        ("review.rounds", "tasks.review_rounds"),
        ("review.cross_vendor", "review.cross_vendor"),
        ("graph.dagr", "graph.dagr"),
        ("roles.order", "roles.order"),
        ("roles.worker.agent", "roles.worker.agent"),
        ("roles.docs_writer.fallback", "roles.docs_writer.fallback"),
        // Any id a key can hold is a role, either case included.
        ("roles.Docs.agent", "roles.Docs.agent"),
        ("roles.QA_2.kind", "roles.QA_2.kind"),
    ];
    for (written, canonical) in cases {
        let key = Key::parse(written).unwrap_or_else(|err| panic!("`{written}`: {err}"));
        assert_eq!(key.name(), canonical, "for `{written}`");
    }
    for refused in [
        "worker",
        "tasks.nope",
        "roles",
        "roles.order.x",
        "roles.worker.nope",
        "roles.my role.agent",
        "roles.docs/1.agent",
        "review",
        "agents.reactions",
        "graph",
        "graph.nope",
    ] {
        assert!(Key::parse(refused).is_err(), "`{refused}` must be refused");
    }
}

#[test]
fn the_graph_program_is_a_key_of_its_own_and_unset_by_default() {
    // Unset is what makes the graph block look for dagr itself: a value nobody
    // set must not be mistaken for a path.
    let resolved = resolve(&File::default(), &Request::default());
    assert_eq!(shown(&resolved, "graph.dagr"), "\"\"");
    assert_eq!(source_of(&resolved, "graph.dagr"), Some(Source::BuiltIn));
    assert_eq!(resolved.graph_dagr(), None, "an empty value is unset");

    let file = you("[graph]\ndagr = \"/opt/dagr/bin/dagr\"\n");
    let resolved = resolve(&file, &Request::default());
    assert_eq!(shown(&resolved, "graph.dagr"), "\"/opt/dagr/bin/dagr\"");
    assert_eq!(source_of(&resolved, "graph.dagr"), Some(Source::You));
    assert_eq!(resolved.graph_dagr(), Some("/opt/dagr/bin/dagr"));

    // A repository's committed file may not point the graph at a program: it is
    // written by whoever works in the repository, and this key runs one.
    let committed = "[graph]\ndagr = \"/tmp/dagr\"\n";
    match parse_repo_committed(committed) {
        Err(SettingsError::NotAllowed { key, .. }) => assert_eq!(key, "graph"),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn a_role_id_may_not_be_order_or_a_key_path() {
    for refused in ["roles.order.agent", "roles.a.b.c", "roles.not an id.agent"] {
        assert!(Key::parse(refused).is_err(), "`{refused}` must be refused");
    }
    // An id a dotted key can hold is a role, whatever its case.
    let key = Key::parse("roles.Upper.agent").expect("an uppercase id is a role");
    assert_eq!(key.name(), "roles.Upper.agent");
    let file = you("[roles.Docs]\nkind = \"worker\"\n");
    let resolved = resolve(&file, &Request::default());
    let docs = resolved.role("Docs").expect("the Docs role");
    assert_eq!(docs.kind.value, RoleKind::Worker);
    assert_eq!(docs.label(), "Docs");
    match Key::parse("roles.order.agent") {
        Err(SettingsError::BadValue { reason, .. }) => {
            assert!(reason.contains("roles.order"), "{reason}")
        }
        Err(SettingsError::UnknownKey { key, .. }) => assert_eq!(key, "roles.order.agent"),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn review_rounds_may_be_off_but_not_negative_or_past_ten() {
    let cases: [(i64, bool); 5] = [(0, true), (1, true), (10, true), (11, false), (-1, false)];
    let key = Key::parse("tasks.review_rounds").expect("the key parses");
    for (rounds, allowed) in cases {
        let checked = key.check(&Value::Number(rounds));
        assert_eq!(checked.is_ok(), allowed, "{rounds}: {checked:?}");
    }
    // Off survives the file: 0 rounds resolves as 0, so no review is asked for.
    let resolved = resolve(
        &you("version = 1\n[tasks]\nreview_rounds = 0\n"),
        &Request::default(),
    );
    assert_eq!(shown(&resolved, "tasks.review_rounds"), "0");
}

#[test]
fn a_value_is_checked_against_the_key_that_takes_it() {
    let cases: [(&str, Value, bool); 8] = [
        ("tasks.must_fix", Value::Text("minor".to_owned()), true),
        ("tasks.must_fix", Value::Text("always".to_owned()), false),
        ("tasks.must_fix", Value::Switch(true), false),
        ("tasks.max_running", Value::Number(10), true),
        ("tasks.max_running", Value::Number(11), false),
        ("tasks.max_running", Value::Number(0), false),
        ("roles.worker.fast", Value::Switch(true), true),
        ("roles.worker.kind", Value::Text("boss".to_owned()), false),
    ];
    for (key, value, allowed) in cases {
        let key = Key::parse(key).expect("the key parses");
        let checked = key.check(&value);
        assert_eq!(
            checked.is_ok(),
            allowed,
            "`{}` = {}: {checked:?}",
            key.name(),
            value.display()
        );
    }
    // A refusal says what the key takes.
    let key = Key::parse("tasks.must_fix").expect("the key parses");
    let message = key
        .check(&Value::Text("always".to_owned()))
        .expect_err("a bad word is refused");
    assert!(
        message.contains("critical, major, minor, trivial"),
        "{message}"
    );
    let key = Key::parse("roles.order").expect("the key parses");
    assert!(
        key.check(&Value::List(vec!["docs".to_owned()])).is_ok(),
        "an id is a fine order item"
    );
    assert!(
        key.check(&Value::List(vec!["Not An Id".to_owned()]))
            .is_err()
    );
}

#[test]
fn a_roles_prompt_is_an_id_or_a_path_and_nothing_else() {
    let key = Key::parse("roles.docs.prompt").expect("the key parses");
    for good in [
        "prompt:docs",
        "prompt:worker",
        "~/prompts/docs.md",
        "/etc/shprd/docs.md",
        "./docs.md",
    ] {
        assert!(
            key.check(&Value::Text(good.to_owned())).is_ok(),
            "{good} names a prompt"
        );
    }
    for bad in ["prompt:", "", "   "] {
        let refused = key
            .check(&Value::Text(bad.to_owned()))
            .expect_err("a prompt nothing can be read from is refused");
        assert!(
            refused.contains("prompt:<id>") || refused.contains("neither"),
            "{bad}: {refused}"
        );
    }
}

#[test]
fn a_value_typed_on_the_command_line_parses_by_its_kind() {
    let key = Key::parse("tasks.max_running").expect("the key parses");
    assert_eq!(
        key.value_from_text("3").expect("a number"),
        Value::Number(3)
    );
    assert!(key.value_from_text("lots").is_err());
    let key = Key::parse("review.cross_vendor").expect("the key parses");
    assert_eq!(
        key.value_from_text("off").expect("a switch"),
        Value::Switch(false)
    );
    let key = Key::parse("roles.docs.fallback").expect("the key parses");
    assert_eq!(
        key.value_from_text("claude, pi").expect("a list"),
        Value::List(vec!["claude".to_owned(), "pi".to_owned()])
    );
    let key = Key::parse("roles.docs.agent").expect("the key parses");
    assert_eq!(
        key.value_from_text("codex").expect("text"),
        Value::Text("codex".to_owned())
    );
}

#[test]
fn a_file_with_another_version_is_refused() {
    match File::parse("version = 2\n") {
        Err(SettingsError::Version { found, expected }) => {
            assert_eq!(found, 2);
            assert_eq!(expected, VERSION);
        }
        other => panic!("expected a version refusal, got {other:?}"),
    }
}

#[test]
fn an_unknown_key_in_a_file_names_the_section_it_is_in() {
    let file = File::parse(
        r#"
        [repos.mine.tasks]
        merge = "checks"
        nope = true
        "#,
    );
    match file {
        Err(SettingsError::UnknownKey { key, .. }) => {
            assert_eq!(key, "repos.mine.tasks.nope")
        }
        other => panic!("expected an unknown key, got {other:?}"),
    }
}

#[test]
fn a_roles_order_list_is_reported_as_a_source() {
    let file = you("[roles]\norder = [\"docs\"]\n\n[roles.docs]\nkind = \"worker\"\n");
    let resolved = resolve(&file, &Request::default());
    assert_eq!(source_of(&resolved, "roles.order"), Some(Source::You));
    // The row shows the list that was set; the order a page draws is the
    // resolved one, which names every role.
    assert_eq!(shown(&resolved, "roles.order"), "[\"docs\"]");
    assert_eq!(
        resolved.order(),
        ["docs", "coordinator", "worker", "reviewer"]
    );
}

#[test]
fn the_host_setting_names_one_host_or_asks_the_machine() {
    assert_eq!(
        resolve(&File::default(), &Request::default()).host(),
        HostChoice::Auto,
        "nothing set: pick the host"
    );
    let file = you("host = \"herdr-desktop\"");
    let resolved = resolve(&file, &Request::default());
    assert_eq!(resolved.host(), HostChoice::HerdrDesktop);
    assert_eq!(source_of(&resolved, "host"), Some(Source::You));
    for word in HOST_WORDS {
        let file = you(&format!("host = {word:?}"));
        assert_eq!(
            resolve(&file, &Request::default()).host().name(),
            word,
            "{word} round-trips"
        );
    }
    // A word this build does not know is refused where it is read, naming the
    // ones it takes; a layer built by hand still resolves to `auto`, so a
    // caller holding an unknown word asks the machine instead of panicking.
    let refused = Key::parse("host").expect("the key parses");
    assert!(refused.check(&Value::Text("hologram".to_owned())).is_err());
    assert!(File::parse("host = \"hologram\"").is_err());
    assert_eq!(
        resolve(&File::default(), &Request::default()).host(),
        HostChoice::Auto
    );
    assert_eq!(
        refused.value_from_text("herdr").expect("a known host"),
        Value::Text("herdr".to_owned())
    );
}

#[test]
fn the_host_setting_is_written_to_the_persons_file() {
    let home = home();
    let loaded = Loaded::read(home.path(), None).expect("an empty home loads");
    let key = Key::parse("host").expect("the key parses");
    let written = loaded
        .write(
            home.path(),
            &Scope::You,
            &key,
            Some(Value::Text("herdr-desktop".to_owned())),
            None,
        )
        .expect("the host is stored");
    assert_eq!(written.resolved.host(), HostChoice::HerdrDesktop);
    let text = std::fs::read_to_string(user_file(home.path())).expect("the file exists");
    assert!(text.contains("host = \"herdr-desktop\""), "{text}");
}

#[test]
fn a_repo_name_is_the_folders_own_name() {
    assert_eq!(
        repo_name(Path::new("/home/me/projects/shprd")).as_deref(),
        Some("shprd")
    );
    assert_eq!(repo_name(Path::new("/")), None);
    assert_eq!(repo_name(Path::new(".")), None);
}

#[test]
fn a_value_round_trips_through_json() {
    for value in [
        Value::Text("checks".to_owned()),
        Value::Number(4),
        Value::Switch(true),
        Value::List(vec!["claude".to_owned(), "pi".to_owned()]),
    ] {
        assert_eq!(Value::from_json(&value.to_json()), Some(value));
    }
    assert_eq!(Value::from_json(&serde_json::json!(null)), None);
    assert_eq!(Value::from_json(&serde_json::json!(1.5)), None);
}

#[test]
fn release_settings_round_trip_per_repository() {
    let home = home();
    let loaded = Loaded::read(home.path(), None).expect("an empty home loads");
    let defaults = loaded.resolve(None).tasks().release;
    assert_eq!(defaults.target, "");
    assert_eq!(defaults.sync, SyncStrategy::Merge);
    assert!(defaults.checks.is_empty());
    // Nothing is hard-coded to main: the run's own branches decide.
    assert_eq!(
        defaults.target_for(Some("integration/m12"), "main"),
        "integration/m12"
    );
    assert_eq!(defaults.target_for(None, "develop"), "develop");

    let scope = Scope::Repo("mine".to_owned());
    let mut loaded = loaded;
    for (key, value) in [
        ("tasks.release_target", Value::Text("release/1".to_owned())),
        ("tasks.release_sync", Value::Text("rebase".to_owned())),
        (
            "tasks.release_checks",
            Value::List(vec!["fmt".to_owned(), "test".to_owned()]),
        ),
    ] {
        let key = Key::parse(key).expect("the key parses");
        key.check(&value).expect("the value fits");
        loaded
            .write(home.path(), &scope, &key, Some(value), None)
            .expect("the write succeeds");
        loaded = Loaded::read(home.path(), None).expect("the file reads back");
    }
    let file = loaded.file.clone();
    let resolved = resolve(
        &file,
        &Request {
            repo: Some("mine"),
            repo_file: None,
            task: None,
        },
    );
    let release = resolved.tasks().release;
    assert_eq!(
        release.target_for(Some("integration/m12"), "main"),
        "release/1"
    );
    assert_eq!(release.sync, SyncStrategy::Rebase);
    assert_eq!(release.checks, ["fmt", "test"]);
    assert_eq!(
        source_of(&resolved, "tasks.release_sync"),
        Some(Source::RepoEntry)
    );
    let bad = Key::parse("tasks.release_sync").expect("parses");
    assert!(bad.check(&Value::Text("squash".to_owned())).is_err());
    assert!(!bad.is_repo_allowed(), "a committed file may not widen it");
}

#[test]
fn the_web_keys_have_defaults_and_read_back_through_their_accessors() {
    let resolved = resolve(&File::default(), &Request::default());
    assert_eq!(shown(&resolved, "web.tunnel"), "\"local\"");
    assert_eq!(shown(&resolved, "web.stable"), "false");
    assert_eq!(resolved.web_tunnel(), "local");
    assert!(!resolved.web_stable());

    let file = you("[web]\ntunnel = \"tunnl\"\nstable = true\n");
    let resolved = resolve(&file, &Request::default());
    assert_eq!(resolved.web_tunnel(), "tunnl");
    assert!(resolved.web_stable());
    assert_eq!(source_of(&resolved, "web.tunnel"), Some(Source::You));
}

#[test]
fn a_file_that_names_the_removed_named_tunnel_falls_back_to_local() {
    assert_eq!(
        WEB_TUNNEL_WORDS,
        ["local", "cloudflared", "ngrok", "tailscale", "tunnl"]
    );
    let file = you("[web]\ntunnel = \"cloudflared-named\"\nstable = true\n\
         cloudflared_name = \"shprd\"\ncloudflared_host = \"shprd.example.org\"\n");
    let resolved = resolve(&file, &Request::default());
    assert_eq!(resolved.web_tunnel(), "local");
    assert!(resolved.web_stable(), "the other keys still read");
    assert!(Key::parse("web.cloudflared_name").is_err());
    let key = Key::parse("web.tunnel").expect("the key parses");
    assert!(key.value_from_text("cloudflared-named").is_err());
    // A word nothing knows reads as the default too.
    assert_eq!(
        resolve(&you("[web]\nstable = false\n"), &Request::default()).web_tunnel(),
        "local"
    );
}

#[test]
fn web_tunnel_takes_only_the_provider_words() {
    let key = Key::parse("web.tunnel").expect("the key parses");
    for word in WEB_TUNNEL_WORDS {
        assert!(key.value_from_text(word).is_ok(), "{word}");
    }
    assert!(key.value_from_text("carrier-pigeon").is_err());
    assert!(File::parse("[web]\ntunnel = \"carrier-pigeon\"\n").is_err());
    assert!(File::parse("[web]\nnonsense = 1\n").is_err());
    assert!(Key::parse("web.nonsense").is_err());
    assert!(Key::parse("web").is_err());
}

#[test]
fn a_repository_may_not_choose_where_a_shell_is_exposed() {
    for key in WEB_KEYS {
        assert!(!Key::Web(key).is_repo_allowed(), "{}", key.name());
    }
    let repo = parse_repo_committed("[web]\ntunnel = \"ngrok\"\n");
    assert!(
        repo.is_err(),
        "a committed [web] table is refused: {repo:?}"
    );
}

#[test]
fn a_web_key_is_written_into_the_web_table() {
    let home = home();
    let loaded = Loaded::read(home.path(), None).expect("an empty home loads");
    let key = Key::parse("web.tunnel").expect("the key parses");
    let written = loaded
        .write(
            home.path(),
            &Scope::You,
            &key,
            Some(Value::Text("tunnl".to_owned())),
            None,
        )
        .expect("the tunnel is stored");
    assert_eq!(written.resolved.web_tunnel(), "tunnl");
    let text = std::fs::read_to_string(user_file(home.path())).expect("the file was written");
    assert!(
        text.contains("[web]") && text.contains("tunnel = \"tunnl\""),
        "{text}"
    );
}

#[test]
fn a_role_is_shown_under_its_own_name_or_its_built_in_one() {
    // The built-in names: the coordinator keeps Shepherdr's word.
    let resolved = resolve(&File::default(), &Request::default());
    let names: std::collections::BTreeMap<_, _> = resolved.role_titles().into_iter().collect();
    assert_eq!(names["coordinator"], "Orchestrator");
    assert_eq!(names["worker"], "Worker");
    assert_eq!(names["reviewer"], "Reviewer");

    // The person's own names.
    let named = resolve(
        &you(
            "[roles.coordinator]\ntitle = \"Orchestrator\"\n[roles.worker]\ntitle = \"Dev\"\n\
             [roles.reviewer]\ntitle = \"QA\"\n",
        ),
        &Request::default(),
    );
    let names: std::collections::BTreeMap<_, _> = named.role_titles().into_iter().collect();
    assert_eq!(names["coordinator"], "Orchestrator");
    assert_eq!(names["worker"], "Dev");
    assert_eq!(names["reviewer"], "QA");
    // The key never changes.
    assert!(named.role("worker").is_some());
}

#[test]
fn an_empty_or_blank_name_falls_back_to_the_built_in_title() {
    assert_eq!(display_title("", "worker"), "Worker");
    assert_eq!(display_title("   \t ", "reviewer"), "Reviewer");
    assert_eq!(display_title("", "coordinator"), "Orchestrator");
    // A custom role falls back to its id.
    assert_eq!(display_title("  ", "docs"), "docs");
}

#[test]
fn a_name_is_trimmed_and_cut_to_the_cap() {
    assert_eq!(display_title("  Dev  team ", "worker"), "Dev team");
    let long = "x".repeat(TITLE_MAX + 10);
    assert_eq!(display_title(&long, "worker").chars().count(), TITLE_MAX);
    // Cutting never leaves a trailing space.
    let spaced = format!("{} tail", "a".repeat(TITLE_MAX - 1));
    assert_eq!(display_title(&spaced, "worker"), "a".repeat(TITLE_MAX - 1));
}

#[test]
fn storing_a_name_trims_it_and_an_empty_one_is_no_value() {
    let key = Key::parse("roles.worker.title").expect("key");
    assert_eq!(
        key.normalized(Some(Value::Text("  Dev ".to_owned()))),
        Some(Value::Text("Dev".to_owned()))
    );
    assert_eq!(key.normalized(Some(Value::Text("   ".to_owned()))), None);
    // Another key is stored as given.
    let other = Key::parse("tasks.base").expect("key");
    assert_eq!(
        other.normalized(Some(Value::Text("  x ".to_owned()))),
        Some(Value::Text("  x ".to_owned()))
    );
}

#[test]
fn a_worker_holds_an_ordered_list_of_program_lines() {
    let file = you(r#"
        version = 1

        [roles.worker]
        agent = "claude"
        model = "claude-haiku-5-5"
        effort = "low"
        fast = true
        perm = "auto"
        agents = ["codex|gpt-5||1|auto", "pi", "claude"]
        "#);
    let worker = resolve(&file, &Request::default())
        .role("worker")
        .expect("the worker role");
    let lines = worker.lines();
    assert_eq!(
        lines
            .iter()
            .map(|line| line.agent.as_str())
            .collect::<Vec<_>>(),
        ["claude", "codex", "pi"],
        "the role's own pick is the first line; a program is listed once"
    );
    assert_eq!(lines[0].model.as_deref(), Some("claude-haiku-5-5"));
    assert!(lines[0].fast);
    assert_eq!(lines[1].model.as_deref(), Some("gpt-5"));
    assert!(lines[1].fast);
    assert_eq!(lines[1].perm.as_deref(), Some("auto"));
    assert_eq!(lines[2].model, None);
}

#[test]
fn an_old_worker_fallback_list_becomes_the_lines_after_the_first() {
    let file = you(r#"
        version = 1

        [roles.worker]
        agent = "claude"
        model = "claude-opus-5-5"
        fallback = ["codex", "pi/some-model"]
        "#);
    let worker = resolve(&file, &Request::default())
        .role("worker")
        .expect("the worker role");
    let lines = worker.lines();
    assert_eq!(lines.len(), 3, "the old key still reads");
    assert_eq!(lines[0].agent_ref(), "claude/claude-opus-5-5");
    assert_eq!(lines[1].agent_ref(), "codex");
    assert_eq!(lines[2].agent_ref(), "pi/some-model");
}

#[test]
fn agents_wins_over_the_old_fallback_once_it_names_lines() {
    let file = you(r#"
        version = 1

        [roles.worker]
        agent = "claude"
        fallback = ["codex"]
        agents = ["pi"]
        "#);
    let worker = resolve(&file, &Request::default())
        .role("worker")
        .expect("the worker role");
    let programs: Vec<String> = worker.lines().into_iter().map(|line| line.agent).collect();
    assert_eq!(programs, ["claude", "pi"]);
}

#[test]
fn a_line_round_trips_through_its_stored_string() {
    let line = WorkerLine {
        agent: "opencode".to_owned(),
        model: Some("anthropic/claude-sonnet-5-5".to_owned()),
        effort: Some("high".to_owned()),
        fast: true,
        perm: None,
    };
    assert_eq!(WorkerLine::parse(&line.encode()), Some(line));
    assert_eq!(
        WorkerLine::parse("|model"),
        None,
        "a line needs its program"
    );
    assert_eq!(WorkerLine::parse(""), None);
}

#[test]
fn an_old_backup_role_is_ignored_without_error() {
    let file = you(r#"
        version = 1

        [roles]
        order = ["coordinator", "worker", "reviewer", "backup", "docs"]

        [roles.backup]
        title = "Backup agent"
        agent = "codex"
        model = "gpt-5"

        [roles.docs]
        kind = "worker"
        "#);
    let resolved = resolve(&file, &Request::default());
    assert_eq!(
        resolved.order(),
        ["coordinator", "worker", "reviewer", "docs"],
        "the retired row is not a custom role"
    );
    assert!(resolved.role("backup").is_none());
    assert!(
        resolved
            .roles()
            .iter()
            .all(|role| role.id != "backup"
                && role.agent.as_ref().is_none_or(|a| a.value != "codex"))
    );
    let rows = resolved.rows();
    assert!(
        rows.iter().all(|row| !row.key.starts_with("roles.backup.")),
        "{:?}",
        rows.iter().map(|row| row.key.clone()).collect::<Vec<_>>()
    );
}

#[test]
fn an_old_reviewer_with_a_fallback_reads_as_two_lines() {
    let file = you(r#"
        version = 1

        [roles.reviewer]
        agent = "codex"
        model = "gpt-5"
        fallback = ["claude/opus"]
        "#);
    let resolved = resolve(&file, &Request::default());
    let lines = resolved.role("reviewer").expect("reviewer").lines();
    let refs: Vec<String> = lines.iter().map(|line| line.agent_ref()).collect();
    assert_eq!(refs, ["codex/gpt-5", "claude/opus"]);

    // The new shape wins over the old key once it holds lines.
    let file = you(r#"
        version = 1

        [roles.reviewer]
        agent = "codex"
        agents = ["pi|deepseek||||"]
        fallback = ["claude/opus"]
        "#);
    let resolved = resolve(&file, &Request::default());
    let lines = resolved.role("reviewer").expect("reviewer").lines();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[1].agent, "pi");
}

#[test]
fn the_gh_account_is_pinned_per_repo_and_empty_by_default() {
    let file = File::parse(
        r#"
        [repos.mine.tasks]
        gh_user = " alice "
        "#,
    )
    .expect("the file parses");
    let ask = |repo: &str| {
        resolve(
            &file,
            &Request {
                repo: Some(repo),
                repo_file: None,
                task: None,
            },
        )
        .tasks()
        .gh_user
    };
    assert_eq!(ask("mine"), "alice");
    assert_eq!(ask("another"), "");
    let key = Key::parse("land.gh_user").expect("the alias parses");
    assert_eq!(key.kind(), Kind::Text);
}

#[test]
fn the_shared_build_cache_is_auto_by_default_and_a_persons_choice() {
    let file = File::parse(
        r#"
        [repos.mine.tasks]
        build_cache = " off "
        [repos.blank.tasks]
        build_cache = "  "
        "#,
    )
    .expect("the file parses");
    let ask = |repo: &str| {
        resolve(
            &file,
            &Request {
                repo: Some(repo),
                repo_file: None,
                task: None,
            },
        )
        .tasks()
        .build_cache
    };
    assert_eq!(ask("another"), "auto");
    assert_eq!(ask("mine"), "off");
    // An empty box is the default, not a switch-off.
    assert_eq!(ask("blank"), "auto");
    assert_eq!(
        Key::parse("tasks.build_cache").expect("parses").kind(),
        Kind::Text
    );
}

#[test]
fn worktree_files_are_per_repo_text_and_empty_by_default() {
    let file = File::parse("[repos.mine.tasks]\nworktree_files = \".env\\nlink:data\"\n")
        .expect("the file parses");
    let ask = |repo: &str| {
        resolve(
            &file,
            &Request {
                repo: Some(repo),
                repo_file: None,
                task: None,
            },
        )
        .tasks()
        .worktree_files
    };
    assert_eq!(ask("mine"), ".env\nlink:data");
    assert_eq!(ask("another"), "");
    let key = Key::parse("tasks.worktree_files").expect("the key parses");
    assert_eq!(key.kind(), Kind::Text);
}

#[test]
fn release_checks_fall_back_to_forge_required_then_all() {
    let names = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let all = names(&["fmt", "lint", "test"]);
    let required = names(&["test"]);
    let mut release = Release {
        target: String::new(),
        sync: SyncStrategy::Merge,
        checks: Vec::new(),
    };
    assert_eq!(release.required_checks(&required, &all), required);
    assert_eq!(release.required_checks(&[], &all), all);
    release.checks = names(&["fmt"]);
    assert_eq!(release.required_checks(&required, &all), names(&["fmt"]));
}

#[test]
fn updates_auto_is_off_by_default_and_is_the_persons_alone() {
    let resolved = resolve(&File::default(), &Request::default());
    assert_eq!(shown(&resolved, "updates.auto"), "false");
    assert!(!resolved.updates_auto());

    let on = resolve(&you("[updates]\nauto = true\n"), &Request::default());
    assert!(on.updates_auto());
    assert_eq!(source_of(&on, "updates.auto"), Some(Source::You));

    let key = Key::parse("updates.auto").expect("the key parses");
    assert_eq!(key.kind(), Kind::Switch);
    assert!(
        !key.is_repo_allowed(),
        "a repository may not start a program on the machine"
    );
    assert!(parse_repo_committed("[updates]\nauto = true\n").is_err());
    assert!(File::parse("[updates]\nnonsense = true\n").is_err());
    assert!(Key::parse("updates.nonsense").is_err());
}

#[test]
fn updates_auto_is_written_into_the_updates_table() {
    let home = home();
    let loaded = Loaded::read(home.path(), None).expect("an empty home loads");
    let key = Key::parse("updates.auto").expect("the key parses");
    let written = loaded
        .write(
            home.path(),
            &Scope::You,
            &key,
            Some(Value::Switch(true)),
            None,
        )
        .expect("the switch is stored");
    assert!(written.resolved.updates_auto());
    let text = std::fs::read_to_string(user_file(home.path())).expect("the file was written");
    assert!(
        text.contains("[updates]") && text.contains("auto = true"),
        "{text}"
    );
}

#[test]
fn a_file_that_still_names_the_retired_self_update_key_loads_and_ignores_it() {
    let document = "version = 1\n[tasks]\nself_update = true\nmax_running = 3\n";
    let file = File::parse(document).expect("the retired key is ignored");
    let resolved = resolve(
        &file,
        &Request {
            repo: None,
            repo_file: None,
            task: None,
        },
    );
    assert_eq!(shown(&resolved, "tasks.max_running"), "3");
    assert!(Key::parse("tasks.self_update").is_err());
    // The repository's committed file may carry it too.
    assert!(parse_repo_committed("version = 1\n[tasks]\nself_update = true\n").is_ok());
}

#[test]
fn sounds_enabled_is_on_by_default_and_is_the_persons_alone() {
    let resolved = resolve(&File::default(), &Request::default());
    assert_eq!(shown(&resolved, "sounds.enabled"), "true");
    assert!(resolved.sounds_enabled());

    let off = resolve(&you("[sounds]\nenabled = false\n"), &Request::default());
    assert!(!off.sounds_enabled());
    assert_eq!(source_of(&off, "sounds.enabled"), Some(Source::You));

    let key = Key::parse("sounds.enabled").expect("the key parses");
    assert_eq!(key.kind(), Kind::Switch);
    assert!(
        !key.is_repo_allowed(),
        "a repository may not silence the person"
    );
    assert!(parse_repo_committed("[sounds]\nenabled = false\n").is_err());
    assert!(File::parse("[sounds]\nnonsense = true\n").is_err());
}

#[test]
fn sounds_enabled_is_written_into_the_sounds_table() {
    let home = home();
    let loaded = Loaded::read(home.path(), None).expect("an empty home loads");
    let key = Key::parse("sounds.enabled").expect("the key parses");
    let written = loaded
        .write(
            home.path(),
            &Scope::You,
            &key,
            Some(Value::Switch(false)),
            None,
        )
        .expect("the switch is stored");
    assert!(!written.resolved.sounds_enabled());
    let text = std::fs::read_to_string(user_file(home.path())).expect("the file was written");
    assert!(
        text.contains("[sounds]") && text.contains("enabled = false"),
        "{text}"
    );
}

#[test]
fn the_disk_floor_defaults_to_fifteen_gigabytes_and_zero_turns_it_off() {
    let resolved = resolve(&File::default(), &Request::default());
    assert_eq!(resolved.tasks().min_free_gb, 15);
    assert_eq!(DEFAULT_MIN_FREE_GB, 15);
    let off = resolve(&you("[tasks]\nmin_free_gb = 0\n"), &Request::default());
    assert_eq!(off.tasks().min_free_gb, 0);
    assert_eq!(resolved.tasks().check_timeout_mins, 60);
    let unlimited = resolve(
        &you("[tasks]\ncheck_timeout_mins = 0\n"),
        &Request::default(),
    );
    assert_eq!(unlimited.tasks().check_timeout_mins, 0);
}

#[test]
fn freeing_build_folders_after_review_is_on_by_default_and_can_be_turned_off() {
    let resolved = resolve(&File::default(), &Request::default());
    assert!(resolved.tasks().free_build);
    let off = resolve(&you("[tasks]\nfree_build = false\n"), &Request::default());
    assert!(!off.tasks().free_build);
}

#[test]
fn protected_paths_are_lines_a_repo_may_name_and_fall_back_to_the_yaml() {
    let key = Key::parse("tasks.protected_paths").expect("the key parses");
    assert_eq!(key.kind(), Kind::Text);
    let resolved = resolve(&File::default(), &Request::default());
    assert!(resolved.tasks().protected_paths.is_empty());

    let home = home();
    let repo = TempDir::new().expect("a temp repo");
    // Nothing set: the yaml's globs are the fallback.
    std::fs::create_dir_all(repo.path().join(".agents")).expect("mkdir");
    std::fs::write(
        repo.path().join(".agents").join("orchestration.yaml"),
        "high_risk_paths:\n  - infra/**\n",
    )
    .expect("write");
    assert_eq!(
        protected_globs(Some(home.path()), repo.path()),
        vec!["infra/**".to_owned()]
    );
    // The repository's committed file names its own, and the yaml is ignored.
    std::fs::create_dir_all(repo.path().join(".shprd")).expect("mkdir");
    std::fs::write(
        repo.path().join(".shprd").join("settings.toml"),
        "version = 1\n[tasks]\nprotected_paths = \"package.json\\ndb/**, *.lock\"\n",
    )
    .expect("write");
    assert_eq!(
        protected_globs(Some(home.path()), repo.path()),
        vec![
            "package.json".to_owned(),
            "db/**".to_owned(),
            "*.lock".to_owned()
        ]
    );
}

#[test]
fn the_check_command_is_a_person_setting_never_a_committed_one() {
    assert_eq!(TaskKey::parse("check_command"), Some(TaskKey::CheckCommand));
    assert!(
        !TaskKey::CheckCommand.is_repo_allowed(),
        "a committed file must not choose what shprd executes"
    );
}

/// A settings file written before the merge mode went away still loads, and the
/// retired key is neither a row nor a key a person can set.
#[test]
fn a_file_naming_the_retired_merge_mode_loads_and_the_key_is_gone() {
    for document in [
        "[tasks]\nmerge = \"ask\"\n",
        "[tasks]\nmerge = \"auto\"\n",
        "[repos.mine.tasks]\nmerge = \"checks\"\n",
    ] {
        let file = File::parse(document).expect("the retired key is read and ignored");
        let resolved = resolve(&file, &Request::default());
        assert!(
            resolved.rows().iter().all(|row| row.key != "tasks.merge"),
            "no row is left for the merge mode"
        );
    }
    assert!(Key::parse("tasks.merge").is_err());
    assert!(Key::parse("land.merge").is_err());
}

#[test]
fn model_lines_keep_one_program_listed_with_two_models() {
    let file = you(r#"
        [roles.reviewer]
        agents = ["pi|glm||", "pi|deepseek||", "pi|glm||", "codex|gpt||"]
        "#);
    let resolved = resolve(&file, &Request::default());
    let role = resolved.role("reviewer").expect("reviewer");
    let refs: Vec<String> = role.model_lines().iter().map(|l| l.agent_ref()).collect();
    assert_eq!(refs, ["pi/glm", "pi/deepseek", "codex/gpt"]);
    // A task still picks a line by its program.
    let programs: Vec<String> = role.lines().into_iter().map(|l| l.agent).collect();
    assert_eq!(programs, ["pi", "codex"]);
}

#[test]
fn generated_paths_and_command_are_empty_by_default_and_never_committed() {
    let resolved = resolve(&File::default(), &Request::default());
    assert!(resolved.tasks().generated_paths.is_empty());
    assert!(resolved.tasks().generated_command.is_empty());
    let set = resolve(
        &you(
            "[tasks]\ngenerated_paths = \"Cargo.lock\\nsnapshots/**, **/*.snap\"\ngenerated_command = \" make gen \"\n",
        ),
        &Request::default(),
    );
    assert_eq!(
        set.tasks().generated_paths,
        vec![
            "Cargo.lock".to_owned(),
            "snapshots/**".to_owned(),
            "**/*.snap".to_owned()
        ]
    );
    assert_eq!(set.tasks().generated_command, "make gen");
    for key in [TaskKey::GeneratedPaths, TaskKey::GeneratedCommand] {
        assert_eq!(TaskKey::parse(key.name()), Some(key));
        assert!(
            !key.is_repo_allowed(),
            "a committed file must not choose what shprd rebuilds or executes"
        );
    }
}
