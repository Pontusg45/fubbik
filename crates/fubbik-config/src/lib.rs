//! Project-level configuration read from `fubbik.toml`.
//!
//! The file is optional and committed with a fork. Its `[features]` table
//! switches whole route groups on or off at server start; every feature is on
//! when the file, the table or a key is absent. Personal settings (secrets,
//! URLs, ports) live in `.env`, not here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A switchable route group. Everything not listed here is `core` and is
/// always mounted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Feature {
    Plans,
    Requirements,
    Matrices,
    Coordination,
    LearningPaths,
    Overlays,
    Ai,
}

impl Feature {
    /// Every feature, in the order `enabled_keys` reports them.
    pub const ALL: [Feature; 7] = [
        Feature::Plans,
        Feature::Requirements,
        Feature::Matrices,
        Feature::Coordination,
        Feature::LearningPaths,
        Feature::Overlays,
        Feature::Ai,
    ];

    /// The key used in `fubbik.toml`'s `[features]` table and in
    /// `GET /api/capabilities`.
    pub fn key(self) -> &'static str {
        match self {
            Feature::Plans => "plans",
            Feature::Requirements => "requirements",
            Feature::Matrices => "matrices",
            Feature::Coordination => "coordination",
            Feature::LearningPaths => "learning_paths",
            Feature::Overlays => "overlays",
            Feature::Ai => "ai",
        }
    }

    /// The feature this one cannot run without, if any.
    pub fn requires(self) -> Option<Feature> {
        match self {
            Feature::Matrices => Some(Feature::Requirements),
            Feature::Coordination => Some(Feature::Plans),
            _ => None,
        }
    }

    fn from_key(key: &str) -> Option<Feature> {
        Feature::ALL.into_iter().find(|f| f.key() == key)
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// Which features are switched on. `Default` turns every feature on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Features {
    enabled: [bool; Feature::ALL.len()],
}

impl Default for Features {
    fn default() -> Self {
        Self {
            enabled: [true; Feature::ALL.len()],
        }
    }
}

impl Features {
    pub fn enabled(&self, feature: Feature) -> bool {
        self.enabled[feature.index()]
    }

    /// Keys of the enabled features, in `Feature::ALL` order.
    pub fn enabled_keys(&self) -> Vec<&'static str> {
        Feature::ALL
            .into_iter()
            .filter(|f| self.enabled(*f))
            .map(Feature::key)
            .collect()
    }
}

/// The top-level tables `fubbik.toml` may contain. A new section is added
/// here and as a field on `RawConfig`.
pub const SECTIONS: &[&str] = &["features", "agents"];

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("unknown section \"{key}\"; valid sections: {valid}", valid = SECTIONS.join(", "))]
    UnknownSection { key: String },
    #[error("unknown feature \"{key}\"; valid features: {valid}", valid = valid_keys())]
    UnknownFeature { key: String },
    #[error("feature \"{feature}\" requires \"{requires}\"")]
    MissingDependency {
        feature: &'static str,
        requires: &'static str,
    },
    #[error("invalid agent \"{name}\": {reason}")]
    InvalidAgent { name: String, reason: &'static str },
    #[error("invalid fubbik.toml: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("cannot read {path}: {source}", path = path.display())]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
}

fn valid_keys() -> String {
    Feature::ALL.map(Feature::key).join(", ")
}

/// The parsed contents of `fubbik.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    pub features: Features,
    pub agents: AgentProfiles,
}

/// An AI agent the orchestrator can assign tasks to, from `[agents.<name>]`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AgentProfile {
    pub name: String,
    /// Launch command template; contains `{prompt_file}` (and optionally
    /// `{session_id}`). Empty only for the reserved `human` profile.
    pub command: String,
    pub description: Option<String>,
    pub strengths: Vec<String>,
    /// Relative cost, 1 (cheap) to 5 (expensive).
    pub cost: u8,
    pub max_parallel: u32,
}

/// Configured agent profiles keyed by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentProfiles(pub BTreeMap<String, AgentProfile>);

impl AgentProfiles {
    pub fn get(&self, name: &str) -> Option<&AgentProfile> {
        self.0.get(name)
    }

    /// Profile names in sorted order.
    pub fn names(&self) -> Vec<&str> {
        self.0.keys().map(String::as_str).collect()
    }

    /// Adds a built-in `claude` profile when no profile is configured.
    pub fn with_builtin_default(mut self) -> Self {
        if self.0.is_empty() {
            self.0.insert(
                "claude".to_string(),
                AgentProfile {
                    name: "claude".to_string(),
                    command: "claude --session-id {session_id} \"$(cat '{prompt_file}')\""
                        .to_string(),
                    description: None,
                    strengths: vec!["implement".to_string()],
                    cost: 2,
                    max_parallel: 3,
                },
            );
        }
        self
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAgent {
    #[serde(default)]
    command: String,
    description: Option<String>,
    #[serde(default)]
    strengths: Vec<String>,
    #[serde(default = "default_cost")]
    cost: u8,
    #[serde(default = "default_max_parallel")]
    max_parallel: u32,
}

fn default_cost() -> u8 {
    1
}

fn default_max_parallel() -> u32 {
    1
}

/// The file's raw shape. Any top-level key not in `SECTIONS` lands in
/// `other` and is rejected, so a typo such as `[feature]` cannot silently
/// leave every feature on.
#[derive(serde::Deserialize)]
struct RawConfig {
    #[serde(default)]
    features: BTreeMap<String, bool>,
    #[serde(default)]
    agents: BTreeMap<String, RawAgent>,
    #[serde(flatten)]
    other: BTreeMap<String, toml::Value>,
}

impl Config {
    pub fn from_toml_str(source: &str) -> Result<Config, ConfigError> {
        let raw: RawConfig = toml::from_str(source)?;
        if let Some(key) = raw.other.into_keys().next() {
            return Err(ConfigError::UnknownSection { key });
        }

        let mut features = Features::default();
        for (key, on) in raw.features {
            let feature = Feature::from_key(&key).ok_or(ConfigError::UnknownFeature { key })?;
            features.enabled[feature.index()] = on;
        }

        for feature in Feature::ALL {
            if let Some(required) = feature.requires()
                && features.enabled(feature)
                && !features.enabled(required)
            {
                return Err(ConfigError::MissingDependency {
                    feature: feature.key(),
                    requires: required.key(),
                });
            }
        }

        let mut agents = BTreeMap::new();
        for (name, a) in raw.agents {
            let bad = |reason| ConfigError::InvalidAgent {
                name: name.clone(),
                reason,
            };
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
            {
                return Err(bad("name must match [a-z0-9_-]+"));
            }
            if name != "human" && !a.command.contains("{prompt_file}") {
                return Err(bad("command must contain {prompt_file}"));
            }
            if !(1..=5).contains(&a.cost) {
                return Err(bad("cost must be 1-5"));
            }
            if a.max_parallel < 1 {
                return Err(bad("max_parallel must be at least 1"));
            }
            agents.insert(
                name.clone(),
                AgentProfile {
                    name,
                    command: a.command,
                    description: a.description,
                    strengths: a.strengths,
                    cost: a.cost,
                    max_parallel: a.max_parallel,
                },
            );
        }

        Ok(Config {
            features,
            agents: AgentProfiles(agents),
        })
    }

    /// Reads the file named by `FUBBIK_CONFIG` if set, otherwise
    /// `./fubbik.toml` if it exists, otherwise returns the default (all
    /// features on).
    pub fn load() -> Result<Config, ConfigError> {
        if let Some(path) = std::env::var_os("FUBBIK_CONFIG") {
            return Self::from_path(Path::new(&path));
        }
        let local = Path::new("fubbik.toml");
        if local.is_file() {
            return Self::from_path(local);
        }
        Ok(Config::default())
    }

    fn from_path(path: &Path) -> Result<Config, ConfigError> {
        let source = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_toml_str(&source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// `load()` reads the process environment and current directory, both of
    /// which are process-global. Every test that touches them holds this lock.
    static PROCESS_STATE: Mutex<()> = Mutex::new(());

    fn all_enabled(features: &Features) -> bool {
        Feature::ALL.iter().all(|f| features.enabled(*f))
    }

    /// Restores the current directory when dropped, so a panicking test
    /// cannot leave the process in a temp dir for the tests after it.
    struct RestoreCwd(std::path::PathBuf);

    impl Drop for RestoreCwd {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.0);
        }
    }

    #[test]
    fn missing_file_enables_everything() {
        let _guard = PROCESS_STATE.lock().unwrap_or_else(|e| e.into_inner());
        // Given
        let dir = tempfile::tempdir().unwrap();
        let _restore = RestoreCwd(std::env::current_dir().unwrap());
        // SAFETY: serialised by PROCESS_STATE; no other thread reads the env.
        unsafe { std::env::remove_var("FUBBIK_CONFIG") };
        std::env::set_current_dir(dir.path()).unwrap();

        // When
        let result = Config::load();

        // Then
        let config = result.unwrap();
        assert!(all_enabled(&config.features));
    }

    #[test]
    fn empty_features_table_enables_everything() {
        // Given
        let source = "[features]\n";

        // When
        let config = Config::from_toml_str(source).unwrap();

        // Then
        assert!(all_enabled(&config.features));
        assert_eq!(
            config.features.enabled_keys(),
            vec![
                "plans",
                "requirements",
                "matrices",
                "coordination",
                "learning_paths",
                "overlays",
                "ai"
            ]
        );
    }

    #[test]
    fn false_disables_one_feature() {
        // Given
        let source = "[features]\nai = false\n";

        // When
        let config = Config::from_toml_str(source).unwrap();

        // Then
        assert!(!config.features.enabled(Feature::Ai));
        for feature in Feature::ALL.iter().filter(|f| **f != Feature::Ai) {
            assert!(
                config.features.enabled(*feature),
                "{feature:?} should be on"
            );
        }
    }

    #[test]
    fn unknown_feature_key_is_rejected() {
        // Given
        let source = "[features]\nplan = false\n";

        // When
        let error = Config::from_toml_str(source).unwrap_err();

        // Then
        assert_eq!(
            error.to_string(),
            "unknown feature \"plan\"; valid features: plans, requirements, matrices, \
             coordination, learning_paths, overlays, ai"
        );
    }

    #[test]
    fn unknown_section_is_rejected() {
        // Given
        let source = "[feature]\nai = false\n";

        // When
        let error = Config::from_toml_str(source).unwrap_err();

        // Then
        assert_eq!(
            error.to_string(),
            "unknown section \"feature\"; valid sections: features, agents"
        );
    }

    #[test]
    fn dependency_is_enforced() {
        // Given
        let source = "[features]\nrequirements = false\n";

        // When
        let error = Config::from_toml_str(source).unwrap_err();

        // Then
        assert_eq!(
            error.to_string(),
            "feature \"matrices\" requires \"requirements\""
        );
    }

    #[test]
    fn example_file_lists_every_feature_turned_on() {
        // Given
        let source = include_str!("../../../fubbik.example.toml");

        // When
        let config = Config::from_toml_str(source).unwrap();
        let raw: RawConfig = toml::from_str(source).unwrap();

        // Then
        assert!(all_enabled(&config.features));
        let listed: Vec<&str> = raw.features.keys().map(String::as_str).collect();
        let mut expected: Vec<&str> = Feature::ALL.map(Feature::key).to_vec();
        expected.sort_unstable();
        assert_eq!(listed, expected);
    }

    #[test]
    fn fubbik_config_env_points_at_a_file() {
        let _guard = PROCESS_STATE.lock().unwrap_or_else(|e| e.into_inner());
        // Given
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("custom.toml");
        std::fs::write(&path, "[features]\noverlays = false\n").unwrap();
        // SAFETY: serialised by PROCESS_STATE; no other thread reads the env.
        unsafe { std::env::set_var("FUBBIK_CONFIG", &path) };

        // When
        let result = Config::load();
        // SAFETY: as above.
        unsafe { std::env::remove_var("FUBBIK_CONFIG") };

        // Then
        let config = result.unwrap();
        assert!(!config.features.enabled(Feature::Overlays));
        assert!(config.features.enabled(Feature::Ai));
    }

    #[test]
    fn agents_section_parses() {
        let source = "[agents.sonnet]\ncommand = \"claude --model sonnet --session-id {session_id} \\\"$(cat '{prompt_file}')\\\"\"\nstrengths = [\"implement\",\"review\"]\ncost = 1\nmax_parallel = 3\n";
        let config = Config::from_toml_str(source).unwrap();
        let p = config.agents.get("sonnet").unwrap();
        assert_eq!(p.max_parallel, 3);
        assert_eq!(p.cost, 1);
        assert_eq!(p.strengths, vec!["implement", "review"]);
    }

    #[test]
    fn agent_defaults() {
        let config = Config::from_toml_str("[agents.x]\ncommand = \"x {prompt_file}\"\n").unwrap();
        let p = config.agents.get("x").unwrap();
        assert_eq!(p.cost, 1);
        assert_eq!(p.max_parallel, 1);
        assert!(p.strengths.is_empty());
    }

    #[test]
    fn agent_command_must_use_prompt_file() {
        let err = Config::from_toml_str("[agents.x]\ncommand = \"claude\"\n").unwrap_err();
        assert!(matches!(
            err,
            ConfigError::InvalidAgent {
                reason: "command must contain {prompt_file}",
                ..
            }
        ));
    }

    #[test]
    fn agent_name_charset() {
        let err = Config::from_toml_str("[agents.\"Bad Name\"]\ncommand = \"x {prompt_file}\"\n")
            .unwrap_err();
        assert!(matches!(
            err,
            ConfigError::InvalidAgent {
                reason: "name must match [a-z0-9_-]+",
                ..
            }
        ));
    }

    #[test]
    fn agent_cost_and_parallel_bounds() {
        let err = Config::from_toml_str("[agents.x]\ncommand = \"x {prompt_file}\"\ncost = 6\n")
            .unwrap_err();
        assert!(matches!(
            err,
            ConfigError::InvalidAgent {
                reason: "cost must be 1-5",
                ..
            }
        ));
        let err =
            Config::from_toml_str("[agents.x]\ncommand = \"x {prompt_file}\"\nmax_parallel = 0\n")
                .unwrap_err();
        assert!(matches!(
            err,
            ConfigError::InvalidAgent {
                reason: "max_parallel must be at least 1",
                ..
            }
        ));
    }

    #[test]
    fn human_profile_needs_no_command() {
        let config = Config::from_toml_str("[agents.human]\ndescription = \"the user\"\n").unwrap();
        let p = config.agents.get("human").unwrap();
        assert_eq!(p.command, "");
        assert_eq!(p.description.as_deref(), Some("the user"));
    }

    #[test]
    fn builtin_default_when_no_agents() {
        let agents = Config::from_toml_str("")
            .unwrap()
            .agents
            .with_builtin_default();
        assert_eq!(agents.names(), vec!["claude"]);
        let p = agents.get("claude").unwrap();
        assert_eq!(
            p.command,
            "claude --session-id {session_id} \"$(cat '{prompt_file}')\""
        );
        assert_eq!(p.cost, 2);
        assert_eq!(p.max_parallel, 3);
        assert_eq!(p.strengths, vec!["implement"]);
        let kept = Config::from_toml_str("[agents.x]\ncommand = \"x {prompt_file}\"\n")
            .unwrap()
            .agents
            .with_builtin_default();
        assert_eq!(kept.names(), vec!["x"]);
    }
}
