//! Model families: who made the model a harness runs, not who ships the CLI.
//!
//! The harness table says which vendor ships a CLI. That is not the vendor of
//! the model: pi, opencode and kilo run other vendors' models. The table in
//! `data/models/families.toml` maps a model id to the family that produced it,
//! so cross-vendor review can compare model families instead of CLI names.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use thiserror::Error;

use crate::detect::vendor_name;
use crate::models::AgentRef;
use crate::spec::HarnessSpec;

/// The only `schema` value this build understands.
pub const SCHEMA: u32 = 1;

/// One model family: the vendor name and the prefixes that name its models.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Family {
    /// The vendor name, e.g. `anthropic`, as [`Families::family_of`] returns it.
    pub name: String,
    /// Lowercase prefixes a model id segment starts with, e.g. `claude`.
    pub prefixes: Vec<String>,
}

/// Every model family, as loaded from `data/models/families.toml`.
///
/// The [`Default`] value knows no family at all: a caller that cannot read the
/// table treats every model as unknown rather than as independent.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Families {
    /// The table format version, [`SCHEMA`] when loaded from a file.
    #[serde(default)]
    pub schema: u32,
    /// One entry per family, in file order.
    #[serde(default, rename = "family")]
    pub families: Vec<Family>,
}

/// Why a model family table could not be loaded.
#[derive(Debug, Error)]
pub enum FamilyError {
    /// The file could not be read.
    #[error("reading `{}`: {source}", path.display())]
    ReadFile {
        /// The file that was read.
        path: PathBuf,
        /// The underlying error.
        source: std::io::Error,
    },
    /// The file is not valid TOML for the schema below.
    #[error("parsing `{}`: {source}", path.display())]
    Parse {
        /// The file that was read.
        path: PathBuf,
        /// The underlying error.
        source: Box<toml::de::Error>,
    },
    /// The file declares a format this build does not read.
    #[error("`{}` has schema {found}, but this build reads schema {expected}", path.display())]
    Schema {
        /// The file that was read.
        path: PathBuf,
        /// The schema it declares.
        found: u32,
        /// The schema this build reads.
        expected: u32,
    },
    /// The file parses but breaks a rule the type system cannot express.
    #[error("`{}`: {reason}", path.display())]
    Invalid {
        /// The file that was read.
        path: PathBuf,
        /// What is wrong with it.
        reason: String,
    },
}

impl Families {
    /// Loads and validates the table at `path`.
    ///
    /// A table is valid when it declares [`SCHEMA`], names every family with a
    /// non-empty lowercase name, gives each family at least one lowercase
    /// prefix, and repeats neither a family name nor a prefix, so a model id
    /// can never match two families.
    pub fn load(path: &Path) -> Result<Families, FamilyError> {
        let source = fs::read_to_string(path).map_err(|source| FamilyError::ReadFile {
            path: path.to_owned(),
            source,
        })?;
        Families::parse(path, &source)
    }

    /// Loads and validates the table already read in, naming `path` in any
    /// error.
    ///
    /// This is [`Families::load`] for a table that is not a file on this
    /// machine: the copy embedded in the binary, which
    /// [`crate::data::DataDir`] reads into text.
    pub(crate) fn parse(path: &Path, source: &str) -> Result<Families, FamilyError> {
        let table: Families = toml::from_str(source).map_err(|source| FamilyError::Parse {
            path: path.to_owned(),
            source: Box::new(source),
        })?;
        if table.schema != SCHEMA {
            return Err(FamilyError::Schema {
                path: path.to_owned(),
                found: table.schema,
                expected: SCHEMA,
            });
        }
        table.validate().map_err(|reason| FamilyError::Invalid {
            path: path.to_owned(),
            reason,
        })?;
        Ok(table)
    }

    /// Checks the rules the type system cannot express; see [`Self::load`].
    fn validate(&self) -> Result<(), String> {
        if self.families.is_empty() {
            return Err("no `[[family]]` entry: the table would know no model".to_owned());
        }
        let mut names: Vec<&str> = Vec::new();
        let mut prefixes: Vec<&str> = Vec::new();
        for family in &self.families {
            if family.name.trim().is_empty() {
                return Err("a family has an empty name".to_owned());
            }
            if !is_word(&family.name) {
                return Err(format!(
                    "the family name `{}` must be lowercase letters, digits or `-`",
                    family.name
                ));
            }
            if names.contains(&family.name.as_str()) {
                return Err(format!("the family `{}` is declared twice", family.name));
            }
            if family.prefixes.is_empty() {
                return Err(format!("the family `{}` has no prefixes", family.name));
            }
            for prefix in &family.prefixes {
                if !is_word(prefix) {
                    return Err(format!(
                        "the prefix `{prefix}` must be lowercase letters, digits or `-`"
                    ));
                }
                if prefixes.contains(&prefix.as_str()) {
                    return Err(format!("the prefix `{prefix}` is declared twice"));
                }
                prefixes.push(prefix);
            }
            names.push(&family.name);
        }
        Ok(())
    }
}

/// Whether `text` is a lowercase word: letters, digits or `-`, not empty.
fn is_word(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

impl Families {
    /// The family of `model`, which is a model id with no program in front.
    ///
    /// The id is split on `/` and every segment is tried, last first: the last
    /// is the model's own name, and the ones before it are providers and
    /// routers (`anthropic/<alias>`, `openrouter/anthropic/...`), any of which
    /// may be the only one naming the vendor. Inside a segment each
    /// `.`-separated word is tried too, so a Bedrock id such as
    /// `us.anthropic.claude-...` reads as anthropic. A match is a
    /// case-insensitive prefix of a word, which is why `claude-opus-5-5` reads
    /// as anthropic and `gpt-5-codex` as openai. [`None`] means the table knows
    /// the model no better than chance.
    pub fn family_of(&self, model: &str) -> Option<&str> {
        let segments: Vec<&str> = model
            .split('/')
            .map(str::trim)
            .filter(|segment| !segment.is_empty())
            .collect();
        let last = segments.len().saturating_sub(1);
        // The last segment is the model's own name, so a prefix of it is a
        // match. The ones before it name a provider or a router, and only the
        // provider's whole name counts: `openai-compatible` is a gateway to
        // anyone's model, not OpenAI's (NA23).
        segments
            .iter()
            .enumerate()
            .rev()
            .find_map(|(at, segment)| self.match_segment(segment, at != last))
    }

    /// The first family one of whose prefixes a word of `segment` starts with
    /// (or equals, for a `provider` segment): the whole segment first, then its
    /// `.`-separated words, last first.
    fn match_segment(&self, segment: &str, provider: bool) -> Option<&str> {
        let lowered = segment.to_ascii_lowercase();
        std::iter::once(lowered.as_str())
            .chain(lowered.split('.').rev().filter(|word| !word.is_empty()))
            .find_map(|word| {
                self.families
                    .iter()
                    .find(|family| {
                        family.prefixes.iter().any(|prefix| {
                            if provider {
                                word == prefix.as_str()
                            } else {
                                word.starts_with(prefix.as_str())
                            }
                        })
                    })
                    .map(|family| family.name.as_str())
            })
    }

    /// The vendor family `model` belongs to when it is not `program`'s own.
    ///
    /// A single-vendor program (`claude`, `codex`) runs only its own vendor's
    /// models, so a model the table places in another family is one it cannot
    /// run: `claude/deepseek/deepseek-v4.1-flash` is the hand-off that kept the
    /// previous program's model. [`None`] when the program runs anyone's models,
    /// when the model is its own vendor's, or when the table does not know the
    /// model (an alias such as `opus` is the program's to resolve).
    pub fn foreign_model(&self, spec: &HarnessSpec, model: &str) -> Option<String> {
        if spec.multi_model {
            return None;
        }
        let own = vendor_name(spec.vendor);
        let family = self.family_of(model)?;
        (family != own && !spec.gateway_families.iter().any(|name| name == family))
            .then(|| family.to_owned())
    }
}

/// The vendor of the model `agent` would actually run.
///
/// A single-model CLI runs its own vendor's models, so its spec's
/// [`HarnessSpec::vendor`] is the answer: `claude/...` is anthropic and
/// `codex/...` is openai. A [`multi_model`](HarnessSpec::multi_model) CLI runs
/// anyone's models, so the family of the named model is the answer, with the
/// provider segment dropped first for a
/// [provider-qualified](crate::spec::ModelsSpec::provider_qualified) harness:
/// `pi/Command Code/deepseek/deepseek-v4.1-flash` is deepseek.
///
/// [`None`] means the answer is unknown, never that the agent is independent:
/// no spec for the program, no model named, or a model no family claims, which
/// is what a router such as `kilo/kilo-auto/free` is.
pub fn agent_vendor(
    agent: &AgentRef,
    specs: &[HarnessSpec],
    families: &Families,
) -> Option<String> {
    let spec = agent.spec(specs)?;
    if !spec.multi_model {
        // A model of another vendor's is one this program will not run, so
        // the program's vendor says nothing about what would answer.
        if let Some(model) = agent.model.as_deref()
            && families.foreign_model(spec, model).is_some()
        {
            return None;
        }
        // A gateway family the spec declares is what answers, so a review of
        // `claude/glm-5` counts as zhipu's, not anthropic's.
        if let Some(model) = agent.model.as_deref()
            && let Some(family) = families.family_of(model)
            && spec.gateway_families.iter().any(|name| name == family)
        {
            return Some(family.to_owned());
        }
        return Some(vendor_name(spec.vendor).to_owned());
    }
    let model = agent.model.as_deref()?;
    // Every segment is read, the provider too: `pi/anthropic/<alias>` names
    // its vendor only in the provider. The model's own name is tried first.
    families.family_of(model).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::{Families, FamilyError, SCHEMA, agent_vendor, is_word};
    use crate::models::AgentRef;
    use crate::spec::{HarnessSpec, load_dir};
    use std::path::Path;

    /// The shipped table, which names every family.
    fn shipped() -> Families {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/models")
            .join("families.toml");
        match Families::load(&path) {
            Ok(table) => table,
            Err(error) => panic!("the shipped family table must load: {error}"),
        }
    }

    #[test]
    fn the_shipped_table_loads_and_declares_the_schema() {
        let table = shipped();
        assert_eq!(table.schema, SCHEMA);
        // Every family the task named is present, named as the cross-vendor
        // rule reports it.
        for name in [
            "anthropic",
            "openai",
            "deepseek",
            "google",
            "zhipu",
            "moonshot",
            "alibaba",
            "xai",
            "minimax",
            "mistral",
            "meta",
        ] {
            assert!(
                table.families.iter().any(|family| family.name == name),
                "the shipped table has no `{name}`"
            );
        }
    }

    /// The shipped harness table, which says which CLIs are multi-model.
    fn harness_specs() -> Vec<HarnessSpec> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/harness");
        match load_dir(&dir) {
            Ok(specs) => specs,
            Err(error) => panic!("the shipped harness table must load: {error}"),
        }
    }

    /// Parses `agent` against the shipped table, which must accept it.
    fn parse(agent: &str, specs: &[HarnessSpec]) -> AgentRef {
        match AgentRef::parse(agent, specs) {
            Ok(parsed) => parsed,
            Err(error) => panic!("`{agent}` should parse: {error}"),
        }
    }

    /// The `claude` harness spec, which the shipped table must hold.
    fn claude_spec(specs: &[HarnessSpec]) -> &HarnessSpec {
        match specs.iter().find(|spec| spec.id == "claude") {
            Some(spec) => spec,
            None => panic!("the shipped specs hold claude"),
        }
    }

    /// NA23: a provider segment counts by its whole name, never by prefix.
    #[test]
    fn a_gateway_provider_is_not_a_vendor() {
        let families = shipped();
        assert_eq!(families.family_of("openai-compatible/my-local-model"), None);
        assert_eq!(families.family_of("openai/gpt-5"), Some("openai"));
        assert_eq!(
            families.family_of("openrouter/anthropic/claude-opus-5-5"),
            Some("anthropic")
        );
        // A model name is still matched by prefix, and a Bedrock id by its word.
        assert_eq!(
            families.family_of("us.anthropic.claude-x"),
            Some("anthropic")
        );
        assert_eq!(
            families.family_of("openai-compatible/qwen3-coder"),
            Some("alibaba")
        );
    }

    /// NA23: a harness may declare the families a gateway lets it run.
    #[test]
    fn a_harness_may_declare_a_gateway_family() {
        let families = shipped();
        let mut specs = harness_specs();
        let agent = parse("claude/glm-5", &specs);
        // Shipped: refused, no vendor.
        let claude = claude_spec(&specs);
        assert!(families.foreign_model(claude, "glm-5").is_some());
        assert_eq!(agent_vendor(&agent, &specs, &families), None);
        // Declared: run, and counted as the gateway family's.
        for spec in specs.iter_mut().filter(|spec| spec.id == "claude") {
            spec.gateway_families = vec!["zhipu".to_owned()];
        }
        let claude = claude_spec(&specs);
        assert!(families.foreign_model(claude, "glm-5").is_none());
        assert!(families.foreign_model(claude, "deepseek-v4").is_some());
        assert_eq!(
            agent_vendor(&agent, &specs, &families).as_deref(),
            Some("zhipu")
        );
    }

    #[test]
    fn the_vendor_of_an_agent_is_the_family_of_its_model() {
        let specs = harness_specs();
        let families = shipped();
        let cases = [
            // A single-model CLI runs its own vendor's models.
            ("claude/claude-opus-5-5", Some("anthropic")),
            ("codex/gpt-5-codex", Some("openai")),
            // Antigravity is Google's, so it is a different vendor from the rest.
            ("antigravity/gemini-4-hydrogen-high", Some("google")),
            ("antigravity", Some("google")),
            ("antigravity/claude-opus-5-5", None),
            // A multi-model CLI is whatever model it runs.
            (
                "pi/Command Code/deepseek/deepseek-v4.1-flash",
                Some("deepseek"),
            ),
            ("pi/openrouter/anthropic/claude-opus-5-5", Some("anthropic")),
            ("pi/Claude Code/claude-sonnet-4", Some("anthropic")),
            ("opencode/deepseek-v4.1-flash-free", Some("deepseek")),
            // The provider names the vendor when the model's alias does not
            // (A41), and a Bedrock id names it in a `.`-separated word.
            ("pi/anthropic/sonnet-latest", Some("anthropic")),
            (
                "pi/amazon-bedrock/us.anthropic.claude-sonnet-4-v1:0",
                Some("anthropic"),
            ),
            // A single-vendor CLI handed another vendor's model will not run
            // it, so its vendor proves nothing (A31).
            ("claude/deepseek/deepseek-v4.1-flash", None),
            ("codex/claude-opus-5-5", None),
            ("claude/opus", Some("anthropic")),
            // A router names no family at all.
            ("kilo/kilo-auto/free", None),
            // No model named, so no family to name.
            ("pi", None),
            ("opencode", None),
        ];
        for (agent, expected) in cases {
            let parsed = parse(agent, &specs);
            assert_eq!(
                agent_vendor(&parsed, &specs, &families).as_deref(),
                expected,
                "for `{agent}`"
            );
        }
    }

    #[test]
    fn a_multi_model_cli_names_a_family_only_through_its_model() {
        // Nothing about the CLI decides: the same program reads as two
        // families, and an unknown program reads as none.
        let specs = harness_specs();
        let families = shipped();
        let multi = HarnessSpec {
            multi_model: false,
            ..parse("pi/Command Code/deepseek/deepseek-v4.1-flash", &specs)
                .spec(&specs)
                .cloned()
                .unwrap_or_else(|| panic!("pi must have a spec"))
        };
        // A single-vendor reading of pi would say `pi`; it must not.
        let deepseek = parse("pi/Command Code/deepseek/deepseek-v4.1-flash", &specs);
        let as_single = [
            multi.clone(),
            parse("claude/opus", &specs)
                .spec(&specs)
                .cloned()
                .unwrap_or_else(|| panic!("claude must have a spec")),
        ];
        // Read as a single-vendor program, a model of another family is one
        // it would not run, so the vendor is unknown; an alias the table does
        // not know reads as the program's own vendor.
        assert_eq!(agent_vendor(&deepseek, &as_single, &families), None);
        let alias = parse("pi/Command Code/house-alias", &specs);
        assert_eq!(
            agent_vendor(&alias, &as_single, &families).as_deref(),
            Some("pi")
        );
        let unknown = AgentRef {
            program: "gemini".to_owned(),
            model: Some("gemini-3-pro".to_owned()),
        };
        assert_eq!(agent_vendor(&unknown, &specs, &families), None);
        assert_eq!(agent_vendor(&unknown, &as_single, &families), None);
    }

    #[test]
    fn a_model_reads_as_the_family_that_made_it() {
        let table = shipped();
        let cases = [
            ("claude-opus-5-5", Some("anthropic")),
            ("Claude-Sonnet-4", Some("anthropic")),
            ("openrouter/anthropic/claude-opus-5-5", Some("anthropic")),
            ("gpt-5-codex", Some("openai")),
            ("o3-mini", Some("openai")),
            ("deepseek-v4.1-flash", Some("deepseek")),
            ("deepseek/deepseek-v4.1-flash", Some("deepseek")),
            ("gemini-3-pro", Some("google")),
            ("z-ai/glm-4.6", Some("zhipu")),
            ("glm-4.6", Some("zhipu")),
            ("kimi-k2", Some("moonshot")),
            ("qwen3-coder", Some("alibaba")),
            ("grok-4", Some("xai")),
            ("MiniMax-M2", Some("minimax")),
            ("codestral-2501", Some("mistral")),
            ("meta/llama-4-70b", Some("meta")),
            ("us.anthropic.claude-sonnet-4-v1:0", Some("anthropic")),
            (
                "amazon-bedrock/us.anthropic.claude-sonnet-4",
                Some("anthropic"),
            ),
            ("anthropic/sonnet-latest", Some("anthropic")),
            // A router names no family, and neither does a free tier.
            ("kilo-auto/free", None),
            ("free", None),
            ("", None),
        ];
        for (model, expected) in cases {
            assert_eq!(table.family_of(model), expected, "for `{model}`");
        }
    }

    /// A temp file holding `text`, and the table it loads to.
    fn load_text(text: &str) -> Result<Families, FamilyError> {
        let dir = match tempfile::TempDir::new() {
            Ok(dir) => dir,
            Err(error) => panic!("{error}"),
        };
        let path = dir.path().join("families.toml");
        if let Err(error) = std::fs::write(&path, text) {
            panic!("{error}");
        }
        Families::load(&path)
    }

    #[test]
    fn a_table_with_an_unknown_schema_is_refused() {
        let text = r#"
schema = 2

[[family]]
name = "anthropic"
prefixes = ["claude"]
"#;
        assert!(matches!(
            load_text(text),
            Err(FamilyError::Schema { found: 2, .. })
        ));
    }

    #[test]
    fn a_table_that_would_match_one_model_twice_is_refused() {
        let repeated = r#"
schema = 1

[[family]]
name = "anthropic"
prefixes = ["claude"]

[[family]]
name = "openai"
prefixes = ["claude", "gpt"]
"#;
        match load_text(repeated) {
            Err(FamilyError::Invalid { reason, .. }) => {
                assert!(reason.contains("`claude` is declared twice"), "{reason}");
            }
            other => panic!("a repeated prefix must be refused, got {other:?}"),
        }
    }

    #[test]
    fn a_table_with_an_uppercase_prefix_or_no_prefix_is_refused() {
        let uppercase = r#"
schema = 1

[[family]]
name = "anthropic"
prefixes = ["Claude"]
"#;
        assert!(matches!(
            load_text(uppercase),
            Err(FamilyError::Invalid { .. })
        ));

        let empty = r#"
schema = 1

[[family]]
name = "anthropic"
prefixes = []
"#;
        assert!(matches!(load_text(empty), Err(FamilyError::Invalid { .. })));

        let no_entries = "schema = 1\n";
        assert!(matches!(
            load_text(no_entries),
            Err(FamilyError::Invalid { .. })
        ));
    }

    #[test]
    fn a_word_is_lowercase_letters_digits_and_dashes() {
        assert!(is_word("glm-4"));
        assert!(is_word("z-ai"));
        assert!(!is_word(""));
        assert!(!is_word("Claude"));
        assert!(!is_word("gpt 5"));
    }

    #[test]
    fn an_unreadable_file_names_itself() {
        let path = Path::new("/nonexistent/shprd/families.toml");
        match Families::load(path) {
            Err(FamilyError::ReadFile { path: named, .. }) => assert_eq!(named, path),
            other => panic!("a missing file must be a read error, got {other:?}"),
        }
    }

    #[test]
    fn a_single_vendor_program_refuses_another_vendors_model() {
        let specs = harness_specs();
        let families = shipped();
        let spec = |id: &str| {
            specs
                .iter()
                .find(|spec| spec.id == id)
                .unwrap_or_else(|| panic!("{id} must have a spec"))
        };
        assert_eq!(
            families
                .foreign_model(spec("claude"), "Command Code/deepseek/deepseek-v4.1-flash")
                .as_deref(),
            Some("deepseek")
        );
        assert_eq!(families.foreign_model(spec("claude"), "opus"), None);
        assert_eq!(
            families.foreign_model(spec("claude"), "claude-opus-5-5"),
            None
        );
        assert_eq!(
            families.foreign_model(spec("codex"), "sonnet-4").as_deref(),
            None,
            "an alias the table does not know is the program's to resolve"
        );
        assert_eq!(
            families.foreign_model(spec("pi"), "anthropic/claude-x"),
            None
        );
    }
}
