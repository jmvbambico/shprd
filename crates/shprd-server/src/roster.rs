//! The roster route: the programs a role may run, with their models, effort
//! levels and access modes.
//!
//! A settings page draws three pickers per role — the program, the model and the
//! effort level — and every choice it may offer comes from one of two tables the
//! binary already carries: the harness table (`data/harness/*.toml`) says which
//! programs exist and what each one takes, and the model catalogs
//! (`data/models/*.toml`, or a program asking itself) say which models a program
//! runs. A Herdr mod has neither, so the service answers both here rather than
//! leaving the page to invent them.
//!
//! Two things this route deliberately does not do:
//!
//! - It never checks anything the person wrote. That is [`crate::settings`]'s
//!   job, with [`shprd_agents::roles`]; this is the menu, not the refusal.
//! - It does not hide a program whose binary is missing. A machine with no
//!   `codex` still has the harness entry, and the person may be about to install
//!   it; a menu that changed shape with `$PATH` would be a menu whose absence
//!   says nothing. The models are what a missing binary costs: a program that
//!   lists its own models answers nothing, which `models_note` says.
//!
//! A program that lists its models itself is asked, with a short bound, because
//! a picker with no models is a text box. Which `$PATH` that call runs with is
//! the binary's to resolve and pass in ([`crate::api::Paths::path_env`]): a
//! service prepared without one reads only the shipped static catalogs, so a
//! test never starts a program on this machine.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use shprd_agents::data::DataDir;
use shprd_agents::detect::{find_binary, vendor_name};
use shprd_agents::families::Families;
use shprd_agents::models::{self, Catalog};
use shprd_agents::spec::{CatalogSource, HarnessSpec};

use crate::dto::{ModelChoiceDto, ModelsSourceDto, PermissionDto, ProgramDto, RosterDto};

/// How long one program's own model listing may take.
///
/// The catalogue feeds a menu, so a slow or hung CLI must not hold the page: a
/// program that does not answer in this long is offered with a text box and the
/// note saying so. The listings run at once, so this is the whole answer's
/// bound, not one program's share of it.
const LIST_TIMEOUT: Duration = Duration::from_secs(3);

/// How long an answer that started programs is served again before they are asked
/// again.
///
/// Every `GET /api/roster` used to run `codex debug models`, `kilo models`,
/// `opencode models` and `pi --list-models`, and an open Settings window asked
/// every 10 s (audit D45). The models a CLI offers change when it is upgraded or
/// signed in, not between two looks at a menu, so one listing a minute is plenty;
/// a request in that minute costs a clone.
pub(crate) const ROSTER_TTL: Duration = Duration::from_secs(60);

/// The answers that ran programs, by what each was read with (the data directory's
/// label and the `PATH`): when it was read, and the answer.
type Cache = HashMap<(String, String), (Instant, RosterDto)>;

/// The roster, from the cache when the same data and `PATH` were read less than
/// [`ROSTER_TTL`] ago. Each data directory and `PATH` has its own entry, so one
/// caller's look never evicts another's.
///
/// Only an answer that started programs is kept: a service told no `PATH` reads
/// the shipped files alone, which is cheap, and a test's answer never leaks into
/// another test's. Requests that arrive while a listing runs wait for it instead
/// of starting their own.
pub(crate) fn cached(
    data: Option<&DataDir>,
    path_env: Option<&str>,
    home: Option<&Path>,
) -> RosterDto {
    static CACHE: Mutex<Option<Cache>> = Mutex::new(None);
    let (Some(dir), Some(env)) = (data, path_env) else {
        return read(data, path_env, home);
    };
    let key = (
        dir.label(),
        format!(
            "{env}\0{}",
            home.map(|path| path.display().to_string())
                .unwrap_or_default()
        ),
    );
    let Ok(mut slot) = CACHE.lock() else {
        return read(data, path_env, home);
    };
    let map = slot.get_or_insert_with(HashMap::new);
    if let Some((at, roster)) = map.get(&key)
        && at.elapsed() < ROSTER_TTL
    {
        return roster.clone();
    }
    let roster = read(data, path_env, home);
    // Answers past their time are dropped, so the map stays as small as the
    // distinct looks of the last minute.
    map.retain(|_, (at, _)| at.elapsed() < ROSTER_TTL);
    // A table that could not be read is not kept: the next look reads it again.
    if !roster.programs.is_empty() {
        map.insert(key, (Instant::now(), roster.clone()));
    }
    roster
}

/// Every program this machine's harness table defines, in the table's order.
///
/// `path_env` is the `PATH` the binary resolved, when it resolved one. It is
/// `None` for a service that was built by hand (a test, for one), and then a
/// program's own list command is not run at all: only the shipped catalogs are
/// read.
pub(crate) fn read(
    data: Option<&DataDir>,
    path_env: Option<&str>,
    home: Option<&Path>,
) -> RosterDto {
    let Some(data) = data else {
        return RosterDto {
            programs: Vec::new(),
            note: Some(format!(
                "this service was not told where the harness table is, so it has no programs to \
                 offer: start `shprd serve` from an install with a data directory (or set {})",
                shprd_agents::harness::DATA_ENV
            )),
        };
    };
    let specs = match data.harness_specs() {
        Ok(specs) => specs,
        Err(error) => {
            return RosterDto {
                programs: Vec::new(),
                note: Some(format!("reading {}: {error}", data.label())),
            };
        }
    };
    // A program that lists its own models is a process, and four of them in a
    // row would make a picker wait four times over. They are started together
    // and read in the table's order, so the answer takes the slowest listing's
    // time rather than their sum.
    let catalogs = listings(&specs, data, path_env, home);
    let families = data.families().unwrap_or_default();
    RosterDto {
        programs: specs
            .iter()
            .zip(catalogs)
            .map(|(spec, catalog)| program(spec, catalog, installed(spec, path_env), &families))
            .collect(),
        note: None,
    }
}

/// Whether `spec`'s CLI is on the `PATH` the binary resolved.
///
/// It is a path lookup, not a probe: the tab bar's "+" menu dims a program it
/// cannot start and nothing else here needs the version or the sign-in (that is
/// `shprd roster`'s job, which runs the CLIs). A service that was told no `PATH`
/// was built by hand, so nothing is claimed to be installed.
fn installed(spec: &HarnessSpec, path_env: Option<&str>) -> bool {
    path_env.is_some_and(|env| find_binary(&spec.detect.binary, env).is_some())
}

/// Every program's catalog, in the specs' order, listed at once.
///
/// The static ones are read here (a file each); the ones a program lists itself
/// run together, each under [`LIST_TIMEOUT`]. `None` is "no list": a program
/// with no catalog, or one whose list failed.
fn listings(
    specs: &[HarnessSpec],
    data: &DataDir,
    path_env: Option<&str>,
    home: Option<&Path>,
) -> Vec<Option<Catalog>> {
    std::thread::scope(|scope| {
        let running: Vec<_> = specs
            .iter()
            .map(|spec| {
                scope.spawn(move || match (spec.models.catalog_source(), path_env) {
                    // A request may read the shipped data, but it starts a
                    // program only when the binary said which `$PATH` to find it
                    // with.
                    (CatalogSource::Static, Some(env)) => models::discovered_catalog(
                        spec,
                        data,
                        env,
                        home.map(shprd_agents::discover::cache_dir).as_deref(),
                    )
                    .ok()
                    .flatten(),
                    (CatalogSource::Static, None) => {
                        models::static_catalog(spec, data).ok().flatten()
                    }
                    (CatalogSource::Command, Some(env)) => {
                        data.catalog(spec, env, home, LIST_TIMEOUT)
                    }
                    (CatalogSource::Command, None) | (CatalogSource::None, _) => None,
                })
            })
            .collect();
        running
            .into_iter()
            .map(|handle| handle.join().ok().flatten())
            .collect()
    })
}

/// One program's entry: its identity and everything a picker offers for it.
fn program(
    spec: &HarnessSpec,
    catalog: Option<Catalog>,
    installed: bool,
    families: &Families,
) -> ProgramDto {
    let source = spec.models.catalog_source();
    let model_choices = catalog
        .as_ref()
        .map(|catalog| models_of(catalog, spec, families))
        .unwrap_or_default();
    let efforts = catalog
        .as_ref()
        .map(|catalog| catalog.efforts.clone())
        // A program whose levels come from `--help` or from its catalog has none
        // in the spec, so an unread catalog leaves them unknown rather than
        // claiming the program takes nothing.
        .filter(|levels| !levels.is_empty())
        .unwrap_or_else(|| spec.models.efforts.levels.clone());
    ProgramDto {
        id: spec.id.clone(),
        name: spec.name.clone(),
        installed,
        signin_hint: Some(spec.detect.signin_hint.trim().to_owned())
            .filter(|hint| !hint.is_empty()),
        vendor: vendor_name(spec.vendor).to_string(),
        multi_model: spec.multi_model,
        needs_provider: spec.models.provider_qualified,
        models_note: note_for(spec, source, &model_choices),
        models: model_choices,
        models_source: match source {
            CatalogSource::Static => ModelsSourceDto::Static,
            CatalogSource::Command => ModelsSourceDto::Command,
            CatalogSource::None => ModelsSourceDto::None,
        },
        efforts,
        fast: spec.fast.available(),
        permissions: spec
            .permissions
            .modes
            .iter()
            .map(|mode| PermissionDto {
                id: mode.id.clone(),
                label: mode.label.clone(),
            })
            .collect(),
        default_permission: spec.permissions.default.clone(),
        readonly_permission: spec.permissions.readonly.clone(),
        permission_across: Some(spec.permissions.across.clone()).filter(|map| !map.is_empty()),
    }
}

/// A catalog's models, as the picker draws them.
fn models_of(catalog: &Catalog, spec: &HarnessSpec, families: &Families) -> Vec<ModelChoiceDto> {
    catalog
        .models
        .iter()
        .map(|model| ModelChoiceDto {
            vendor: if spec.multi_model {
                // Every segment is read, the provider's too, as
                // `shprd_agents::families::agent_vendor` reads it.
                families.family_of(&model.id).map(str::to_owned)
            } else {
                Some(vendor_name(spec.vendor).to_owned())
            },
            id: model.id.clone(),
            name: model.name.clone(),
            efforts: model.efforts.clone(),
            default_effort: model.default_effort.clone(),
            fast: model.fast,
        })
        .collect()
}

/// Why there are no models, when there are none.
///
/// A list that is there is not explained: the picker shows the models, and a
/// sentence about where they came from would be one line of noise per program.
fn note_for(
    spec: &HarnessSpec,
    source: CatalogSource,
    models: &[ModelChoiceDto],
) -> Option<String> {
    if !models.is_empty() {
        return None;
    }
    match source {
        CatalogSource::Static => Some(String::from(
            "its catalog in the shipped data lists no model, so type one",
        )),
        CatalogSource::Command => {
            let command = spec
                .models
                .list_command
                .as_ref()
                .map(|parts| parts.join(" "))
                .unwrap_or_else(|| spec.id.clone());
            Some(format!(
                "`{command}` gave no model list, so type a model id"
            ))
        }
        CatalogSource::None => Some(String::from("it names no model list, so type a model id")),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::path::Path;

    use super::*;

    /// The shipped `data/` directory: the real harness and family tables.
    fn shipped() -> DataDir {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data")
            .canonicalize()
            .expect("the shipped data directory");
        DataDir::resolve(Some(&path), None)
    }

    /// A stand-in `claude` in `dir` that prints a version and carries two model
    /// ids, so no test reads a real Claude Code off the machine's `PATH`.
    #[cfg(unix)]
    fn fake_claude(dir: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join("claude");
        std::fs::write(
            &script,
            "#!/bin/sh\ncase \"$1\" in\n  --version) echo '2099.0.0 (Claude Code)' ;;\n  *) echo 'opus sonnet claude-opus-5-6' ;;\nesac\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Discovery runs the stand-in `claude` and writes its cache under the home
    /// the caller passed, never under `$SHPRD_HOME` or the real `$HOME`.
    #[cfg(unix)]
    #[test]
    fn claude_discovery_caches_under_the_home_it_is_given() {
        let bin = tempfile::tempdir().unwrap();
        fake_claude(bin.path());
        let home = tempfile::tempdir().unwrap();
        let env = bin.path().display().to_string();
        let roster = read(Some(&shipped()), Some(&env), Some(home.path()));
        assert_eq!(
            program_of(&roster, "claude").models_source,
            ModelsSourceDto::Static
        );
        let cache = shprd_agents::discover::cache_dir(home.path());
        assert!(cache.starts_with(home.path()));
        assert!(
            std::fs::read_dir(&cache).is_ok_and(|mut entries| entries.next().is_some()),
            "the version's ids are cached under the given home: {cache:?}"
        );

        // No home: discovery still runs but nothing is written anywhere.
        let none = read(Some(&shipped()), Some(&env), None);
        assert!(!program_of(&none, "claude").models.is_empty());
    }

    /// A program that lists its own models is asked once per [`ROSTER_TTL`], not
    /// once per request (D45): a stand-in `opencode` counts its starts.
    #[cfg(unix)]
    #[test]
    fn a_second_look_within_the_ttl_starts_no_program() {
        use std::os::unix::fs::PermissionsExt;
        let bin = tempfile::tempdir().unwrap();
        let count = bin.path().join("starts");
        let script = bin.path().join("opencode");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho start >> '{}'\necho 'shprd-test/model-2099'\n",
                count.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let env = bin.path().display().to_string();
        let home = tempfile::tempdir().unwrap();
        let data = shipped();
        let first = cached(Some(&data), Some(&env), Some(home.path()));
        let again = cached(Some(&data), Some(&env), Some(home.path()));
        assert_eq!(first, again);
        let starts = std::fs::read_to_string(&count).unwrap_or_default();
        assert_eq!(starts.lines().count(), 1, "one listing for two looks");
        assert!(program_of(&first, "opencode").installed);
    }

    /// Different data directories and `PATH`s each keep their own cache entry:
    /// looking with another data directory or `PATH` never evicts the first, so
    /// one test's roster cannot make another test start its programs again.
    #[cfg(unix)]
    #[test]
    fn different_data_dirs_and_paths_do_not_evict_each_other() {
        use std::os::unix::fs::PermissionsExt;

        let shipped_harness =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/harness/opencode.toml");
        let data_dir = || {
            let dir = tempfile::tempdir().unwrap();
            let harness = dir.path().join("harness");
            std::fs::create_dir_all(&harness).unwrap();
            std::fs::copy(&shipped_harness, harness.join("opencode.toml")).unwrap();
            let data = DataDir::resolve(Some(dir.path()), None);
            (dir, data)
        };
        let (_dir_a, data_a) = data_dir();
        let (_dir_b, data_b) = data_dir();

        let bin_with_count = |model: &str| {
            let bin = tempfile::tempdir().unwrap();
            let count = bin.path().join("starts");
            let script = bin.path().join("opencode");
            std::fs::write(
                &script,
                format!(
                    "#!/bin/sh\necho start >> '{}'\necho '{model}'\n",
                    count.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            let env = bin.path().display().to_string();
            (bin, env, count)
        };
        let home = tempfile::tempdir().unwrap();
        let (_bin_a, env_a, count_a) = bin_with_count("shprd-test/model-a-2099");
        let (_bin_b, env_b, count_b) = bin_with_count("shprd-test/model-b-2099");
        let starts = |count: &Path| {
            std::fs::read_to_string(count)
                .unwrap_or_default()
                .lines()
                .count()
        };

        // One cache slot shared by all keys would re-run `env_a` when `data_b`
        // replaces `data_a`, and `env_b` when it replaces `env_a`.
        let first = cached(Some(&data_a), Some(&env_a), Some(home.path()));
        assert_eq!(starts(&count_a), 1);
        let _other_data = cached(Some(&data_b), Some(&env_a), Some(home.path()));
        assert_eq!(starts(&count_a), 2, "a new data directory lists once");
        assert_eq!(
            cached(Some(&data_a), Some(&env_a), Some(home.path())),
            first
        );
        assert_eq!(starts(&count_a), 2, "data_a's answer is still cached");

        let other_path = cached(Some(&data_a), Some(&env_b), Some(home.path()));
        assert_eq!(starts(&count_b), 1);
        let _again_a = cached(Some(&data_a), Some(&env_a), Some(home.path()));
        assert_eq!(starts(&count_a), 2, "env_a's answer is still cached");
        assert_eq!(
            cached(Some(&data_a), Some(&env_b), Some(home.path())),
            other_path
        );
        assert_eq!(starts(&count_b), 1, "env_b's answer is still cached");
        let _again_b_data = cached(Some(&data_b), Some(&env_a), Some(home.path()));
        assert_eq!(starts(&count_a), 2, "data_b's answer is still cached");
    }

    /// A stand-in `agy` that answers like 1.5.25 (`models` prints one
    /// `<id><TAB><name>` a line): the roster lists its models, its levels and its
    /// modes, and says it is Google's.
    #[cfg(unix)]
    #[test]
    fn a_stand_in_agy_is_listed_with_its_models_levels_and_modes() {
        use std::os::unix::fs::PermissionsExt;
        let bin = tempfile::tempdir().unwrap();
        let script = bin.path().join("agy");
        std::fs::write(
            &script,
            "#!/bin/sh\ncase \"$1\" in\n  --version) echo 1.5.25 ;;\n  models) echo 'Fetching available models...' >&2; printf 'gemini-4-hydrogen-high\\tGemini 4 Hydrogen (High)\\ngemini-4-hydrogen-low\\tGemini 4 Hydrogen (Low)\\n' ;;\nesac\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let env = bin.path().display().to_string();
        let home = tempfile::tempdir().unwrap();
        let roster = cached(Some(&shipped()), Some(&env), Some(home.path()));
        let agy = program_of(&roster, "antigravity");
        assert!(agy.installed);
        assert_eq!(agy.name, "Antigravity");
        assert_eq!(agy.vendor, "google");
        assert!(!agy.multi_model);
        let models: Vec<&str> = agy.models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(models, ["gemini-4-hydrogen-high", "gemini-4-hydrogen-low"]);
        assert_eq!(agy.efforts, ["low", "medium", "high", "xhigh", "max"]);
        let modes: Vec<&str> = agy
            .permissions
            .iter()
            .map(|mode| mode.id.as_str())
            .collect();
        assert_eq!(modes, ["plan", "accept-edits", "auto", "sandbox", "full"]);
        assert_eq!(agy.default_permission.as_deref(), Some("plan"));
        assert_eq!(agy.readonly_permission.as_deref(), Some("plan"));
        let across = agy.permission_across.as_ref().expect("an across table");
        assert_eq!(
            across.get("codex:read-only").map(String::as_str),
            Some("plan")
        );
    }

    /// The entry called `id`.
    fn program_of(roster: &RosterDto, id: &str) -> ProgramDto {
        roster
            .programs
            .iter()
            .find(|program| program.id == id)
            .unwrap_or_else(|| panic!("no program `{id}` in {}", roster.programs.len()))
            .clone()
    }

    #[test]
    fn every_program_in_the_harness_table_is_offered() {
        let roster = read(Some(&shipped()), None, None);
        let ids: Vec<&str> = roster
            .programs
            .iter()
            .map(|program| program.id.as_str())
            .collect();
        assert_eq!(
            ids,
            ["antigravity", "claude", "codex", "kilo", "opencode", "pi"]
        );
        assert_eq!(roster.note, None);
    }

    #[test]
    fn a_static_catalog_is_read_without_running_anything() {
        // No `$PATH`: the service was prepared by hand, so no program may be
        // started. Claude Code's models are in the shipped data, so it still
        // has a full picker.
        let roster = read(Some(&shipped()), None, None);
        let claude = program_of(&roster, "claude");
        assert_eq!(claude.models_source, ModelsSourceDto::Static);
        let ids: Vec<&str> = claude
            .models
            .iter()
            .map(|model| model.id.as_str())
            .collect();
        assert_eq!(
            ids,
            [
                "fable",
                "fable[1m]",
                "claude-fable-5-1",
                "opus",
                "opus[1m]",
                "sonnet",
                "sonnet[1m]",
                "haiku",
                "claude-opus-5-6",
                "claude-opus-5-5",
                "claude-sonnet-5-6",
                "claude-sonnet-5-5",
                "claude-haiku-5-5"
            ],
            "Haiku and the one-million-token variants are listed, in the ids the CLI takes"
        );
        let names: Vec<&str> = claude
            .models
            .iter()
            .map(|model| model.name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "Fable 5.2",
                "Fable 5.2 · 1M",
                "Fable 5.1",
                "Opus 5.6",
                "Opus 5.6 · 1M",
                "Sonnet 5.6",
                "Sonnet 5.6 · 1M",
                "Haiku 5.5",
                "Opus 5.6",
                "Opus 5.5",
                "Sonnet 5.6",
                "Sonnet 5.5",
                "Haiku 5.5"
            ]
        );
        assert!(
            claude.models[3].fast && !claude.models[7].fast,
            "fast is Opus's"
        );
        assert_eq!(claude.efforts, ["low", "medium", "high", "xhigh", "max"]);
        assert_eq!(claude.default_permission.as_deref(), Some("manual"));
        let modes: Vec<&str> = claude
            .permissions
            .iter()
            .map(|mode| mode.id.as_str())
            .collect();
        assert!(modes.contains(&"auto"), "{modes:?}");
        assert!(claude.fast, "Claude Code has a fast mode");
        assert_eq!(claude.models_note, None);
    }

    #[test]
    fn a_program_that_lists_its_models_is_not_asked_without_a_path() {
        // pi lists its models itself; with no `$PATH` passed in it is offered
        // with a note and no models, never with a list this machine might have.
        let roster = read(Some(&shipped()), None, None);
        let pi = program_of(&roster, "pi");
        assert_eq!(pi.models_source, ModelsSourceDto::Command);
        assert!(pi.models.is_empty());
        assert!(pi.needs_provider, "pi names its provider in the model id");
        let note = pi.models_note.unwrap_or_default();
        assert!(note.contains("--list-models"), "{note}");
        assert!(note.contains("type a model id"), "{note}");
    }

    /// A service built by hand (no `$PATH`) never starts a program to list its
    /// models, Claude Code included: a stand-in `claude` that records every run
    /// is not started and no cache is written under the temp home.
    #[cfg(unix)]
    #[test]
    fn a_program_that_lists_its_own_models_is_not_run_by_a_hand_built_service() {
        use std::os::unix::fs::PermissionsExt as _;

        let bin = tempfile::TempDir::new().expect("a temp dir");
        let marker = bin.path().join("ran");
        let script = bin.path().join("claude");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho run >> '{}'\necho 1.0.0\n",
                marker.display()
            ),
        )
        .expect("a stand-in claude");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("executable");
        let home = tempfile::TempDir::new().expect("a temp home");
        let roster = read(Some(&shipped()), None, Some(home.path()));
        let claude = program_of(&roster, "claude");
        assert_eq!(claude.models_source, ModelsSourceDto::Static);
        assert!(!marker.exists(), "no claude was started");
        assert_eq!(
            std::fs::read_dir(home.path()).expect("the home").count(),
            0,
            "nothing was cached under the home"
        );
    }

    /// Codex's own catalog is read even when it is bigger than a pipe buffer: the
    /// real `codex debug models` prints about 260 KB, which a probe that does not
    /// drain its pipe reads as a timeout, so the picker had no Codex models.
    #[cfg(unix)]
    #[test]
    fn codex_models_come_from_codex_even_when_its_catalog_is_large() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::TempDir::new().expect("a temp dir");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../shprd-agents/tests/fixtures/codex-models.json");
        let script = dir.path().join("codex");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\ncat '{}'\nhead -c 300000 /dev/zero | tr '\\0' ' '\n",
                fixture.display()
            ),
        )
        .expect("a fake codex");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("executable");
        fake_claude(dir.path());
        let home = tempfile::TempDir::new().expect("a temp home");
        let path = format!("{}:/usr/bin:/bin", dir.path().display());
        let roster = read(Some(&shipped()), Some(&path), Some(home.path()));
        let codex = program_of(&roster, "codex");
        assert!(codex.installed);
        assert!(!codex.models.is_empty(), "{:?}", codex.models_note);
        assert!(
            codex.models.iter().all(|model| !model.id.is_empty()),
            "every listed model has the id codex takes"
        );
    }

    #[test]
    fn a_service_with_no_data_directory_says_so() {
        let roster = read(None, None, None);
        assert!(roster.programs.is_empty());
        let note = roster.note.unwrap_or_default();
        assert!(note.contains("SHPRD_DATA_DIR"), "{note}");
    }

    #[test]
    fn a_broken_harness_table_is_a_note_and_no_programs() {
        let dir = tempfile::TempDir::new().expect("a temp dir");
        let harness = dir.path().join("harness");
        std::fs::create_dir_all(&harness).expect("the harness dir");
        std::fs::write(harness.join("claude.toml"), "id = \"claude\"\n").expect("a broken spec");
        let data = DataDir::resolve(Some(dir.path()), Some(Path::new("/nonexistent-data-home")));
        let roster = read(Some(&data), None, None);
        assert!(roster.programs.is_empty());
        assert!(
            roster.note.unwrap_or_default().contains("harness"),
            "the note names what could not be read"
        );
    }
}
