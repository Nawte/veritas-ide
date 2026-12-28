use anyhow;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt::{self, Debug, Display};
use std::path::Path;

// --- SecretString Wrapper ---

/// A wrapper for sensitive strings that ensures they are never printed raw.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    /// Creates a new SecretString from any string-like type.
    pub fn new(s: impl Into<String>) -> Self {
        SecretString(s.into())
    }

    /// Exposes the raw secret value (use with caution).
    pub fn expose(&self) -> &str {
        &self.0[..]
    }
}

impl Serialize for SecretString {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        // When serializing (e.g., to JSON/TOML), we still want it represented safely.
        serializer.serialize_str("[REDACTED]")
    }
}

impl<'de> Deserialize<'de> for SecretString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        // When deserializing, we assume the input is valid and wrap it.
        let s = String::deserialize(deserializer)?;
        Ok(SecretString(s))
    }
}

impl Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[REDACTED]")
    }
}

impl Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[REDACTED]")
    }
}


// --- Configuration Structs ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalModelConfig {
    #[serde(default = "default_base_url")]
    pub base_url: String,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
}

impl Default for LocalModelConfig {
    fn default() -> Self {
        LocalModelConfig {
            base_url: default_base_url(),
            model: default_model(),
            timeout_secs: default_timeout_secs(),
        }
    }
}

fn default_base_url() -> String {
    "http://127.0.0.1:1234/v1".to_string()
}
fn default_model() -> String {
    "google/gemma-4-e4b".to_string()
}
pub const DEFAULT_LOCAL_TIMEOUT_SECS: u64 = 300;

pub fn parse_local_timeout(input: &str) -> anyhow::Result<u64> {
    let input = input.trim();
    let parsed = if !input.is_empty() && input.bytes().all(|b| b.is_ascii_digit()) {
        input.parse::<u64>().ok()
    } else {
        None
    };
    match parsed {
        Some(n) if n > 0 => Ok(n),
        _ => anyhow::bail!("local.timeout_secs must be a positive integer (seconds)"),
    }
}

fn default_timeout_secs() -> u64 {
    DEFAULT_LOCAL_TIMEOUT_SECS
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CuratedApiConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_curated_base_url")]
    pub base_url: String,
    // API key is optional and sensitive
    pub api_key: Option<SecretString>,
    #[serde(default = "default_specialty")]
    pub specialty: String,
}

impl Default for CuratedApiConfig {
    fn default() -> Self {
        CuratedApiConfig {
            enabled: false,
            base_url: default_curated_base_url(),
            api_key: None, // Explicitly set to None for default
            specialty: default_specialty(),
        }
    }
}

pub const CONTEXT_BUDGET_STANDARD: usize = 48_000;
pub const CONTEXT_BUDGET_HIGH: usize = 96_000;
/// Max removes the IDE's character limits; the model's own context window still applies.
pub const CONTEXT_BUDGET_MAX: usize = 0;

/// Continual Intelligence context settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiConfig {
    /// Total rated-context budget in characters. 0 = Max (unlimited).
    /// When unset, a workspace inherits the global setting, otherwise Standard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_budget_chars: Option<usize>,

    #[serde(skip)]
    pub inherited_context_budget_chars: Option<usize>,
}

impl CiConfig {
    pub fn is_unset(&self) -> bool {
        self.context_budget_chars.is_none()
    }
}

/// Independent character budgets for the rated-context slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextBudget {
    pub total: usize,
    pub docs: usize,
    pub code: usize,
    pub local: usize,
    pub unlimited: bool,
}

impl ContextBudget {
    pub fn from_total(total: usize) -> Self {
        if total == CONTEXT_BUDGET_MAX {
            return Self {
                total: usize::MAX,
                docs: usize::MAX,
                code: usize::MAX,
                local: usize::MAX,
                unlimited: true,
            };
        }
        let docs = total / 4;
        let code = total / 2;
        let local = total - docs - code;
        Self { total, docs, code, local, unlimited: false }
    }

    pub fn limit(text: &str, max: usize) -> String {
        if max == usize::MAX {
            text.to_string()
        } else {
            text.chars().take(max).collect()
        }
    }

    pub fn local_items(&self) -> usize {
        if self.unlimited {
            usize::MAX
        } else {
            (self.total / 3_000).max(8)
        }
    }
}

pub fn parse_context_budget(input: &str) -> anyhow::Result<usize> {
    let input = input.trim().to_ascii_lowercase();
    match input.as_str() {
        "standard" => return Ok(CONTEXT_BUDGET_STANDARD),
        "high" => return Ok(CONTEXT_BUDGET_HIGH),
        "max" | "unlimited" => return Ok(CONTEXT_BUDGET_MAX),
        _ => {}
    }
    let parsed = if !input.is_empty() && input.bytes().all(|b| b.is_ascii_digit()) {
        input.parse::<usize>().ok()
    } else {
        None
    };
    match parsed {
        Some(n) if n as u128 <= i64::MAX as u128 => Ok(n),
        _ => anyhow::bail!(
            "ci.context_budget_chars must be standard, high, max, or a whole number of characters (0 = Max)"
        ),
    }
}

pub fn describe_context_budget(total: usize) -> String {
    if total == CONTEXT_BUDGET_MAX {
        return "Max (unlimited)".to_string();
    }
    let b = ContextBudget::from_total(total);
    let name = match total {
        CONTEXT_BUDGET_STANDARD => "Standard",
        CONTEXT_BUDGET_HIGH => "High",
        _ => "Custom",
    };
    format!(
        "{} ({} characters: {} docs, {} code, {} local context)",
        name, total, b.docs, b.code, b.local
    )
}

impl CuratedApiConfig {
    /// Saved configuration keys take precedence. A non-empty CURATED_API_KEY is
    /// used only as a runtime fallback, matching the frontier API key convention.
    /// The fallback is never stored in the configuration.
    pub fn resolve_api_key_with(&self, env_key: Option<String>) -> Option<SecretString> {
        if let Some(saved) = &self.api_key {
            let value = saved.expose().trim();
            if !value.is_empty() && value != "[REDACTED]" {
                return Some(saved.clone());
            }
        }
        if let Some(key) = env_key.filter(|v| !v.trim().is_empty()) {
            return Some(SecretString::new(key));
        }
        self.api_key.clone()
    }

    pub fn resolve_api_key(&self) -> Option<SecretString> {
        self.resolve_api_key_with(std::env::var("CURATED_API_KEY").ok())
    }
}

/// Privacy and data-sharing settings.
/// Data sharing is strictly opt-in (default OFF) and telemetry is always disabled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivacyConfig {
    #[serde(default)]
    pub data_sharing: bool,
    #[serde(default)]
    pub setup_completed: bool,
    #[serde(default)]
    pub telemetry: bool,
}

impl Default for PrivacyConfig {
    fn default() -> Self {
        PrivacyConfig {
            data_sharing: false,
            setup_completed: false,
            telemetry: false,
        }
    }
}

fn default_curated_base_url() -> String {
    "http://127.0.0.1:8080".to_string()
}
fn default_specialty() -> String {
    "rust".to_string()
}


#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrontierConfig {
    // Keys are optional and sensitive
    pub openai_key: Option<SecretString>,
    pub anthropic_key: Option<SecretString>,
    pub xai_key: Option<SecretString>,
    pub gemini_key: Option<SecretString>,
    #[serde(default = "default_provider")]
    pub default_provider: String,
}

impl Default for FrontierConfig {
    fn default() -> Self {
        FrontierConfig {
            openai_key: None,
            anthropic_key: None,
            xai_key: None,
            gemini_key: None,
            default_provider: "openai".to_string(),
        }
    }
}

fn default_provider() -> String {
    "openai".to_string()
}

fn default_mcp_enabled() -> bool {
    true
}

fn is_mcp_enabled(enabled: &bool) -> bool {
    *enabled
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub transport: String,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub url: Option<String>,
    /// Existing configurations without this field remain enabled.
    #[serde(default = "default_mcp_enabled", skip_serializing_if = "is_mcp_enabled")]
    pub enabled: bool,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        McpServerConfig {
            name: String::new(),
            transport: String::new(),
            command: None,
            args: Vec::new(),
            url: None,
            enabled: true,
        }
    }
}

/// The complete application configuration structure.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    // Use #[serde(default)] to ensure defaults are used if the field is missing in the source file.
    #[serde(default)]
    pub local: LocalModelConfig,

    #[serde(default)]
    pub curated_api: CuratedApiConfig,

    #[serde(default)]
    pub frontier: FrontierConfig,

    // This list might be empty by default or populated from config.
    #[serde(default)]
    pub mcp_servers: Vec<McpServerConfig>,

    #[serde(default)]
    pub privacy: PrivacyConfig,

    #[serde(default, skip_serializing_if = "CiConfig::is_unset")]
    pub ci: CiConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        AppConfig {
            local: LocalModelConfig::default(),
            curated_api: CuratedApiConfig::default(),
            frontier: FrontierConfig::default(),
            mcp_servers: Vec::new(),
            privacy: PrivacyConfig::default(),
            ci: CiConfig::default(),
        }
    }
}

// --- Loading Implementations ---

impl AppConfig {
    /// Resolve the context budget without persisting a process-only environment override.
    pub fn context_budget_with(&self, env_value: Option<&str>) -> ContextBudget {
        let total = env_value
            .and_then(|v| parse_context_budget(v).ok())
            .or(self.ci.context_budget_chars)
            .or(self.ci.inherited_context_budget_chars)
            .unwrap_or(CONTEXT_BUDGET_STANDARD);
        ContextBudget::from_total(total)
    }

    pub fn context_budget(&self) -> ContextBudget {
        let env = std::env::var("VERITAS_CONTEXT_BUDGET_CHARS").ok();
        self.context_budget_with(env.as_deref())
    }

    /// Loads configuration from a TOML formatted string.
    pub fn from_toml_str(toml_str: &str) -> anyhow::Result<Self> {
        let config: Self = toml::from_str(toml_str)?;
        Ok(config)
    }

    /// Loads configuration from a JSON formatted string.
    pub fn from_json_str(json_str: &str) -> anyhow::Result<Self> {
        let config: Self = serde_json::from_str(json_str)?;
        Ok(config)
    }

    /// Attempts to load configuration from a file path, overwriting defaults.
    pub fn load_from_file(path: &Path) -> anyhow::Result<Self> {
        let content = std::fs::read_to_string(path)?;
        // We assume TOML is the preferred format for file loading in this context.
        let config = AppConfig::from_toml_str(&content)?;
        anyhow::ensure!(config.local.timeout_secs > 0, "local.timeout_secs must be greater than zero");
        Ok(config)
    }

    /// Applies environment variables provided as a map, overriding existing values.
    pub fn apply_env_from_map(&mut self, map: &HashMap<String, String>) {
        if let Some(timeout) = map.get("LOCAL_TIMEOUT_SECS").and_then(|s| parse_local_timeout(s).ok()) {
            self.local.timeout_secs = timeout;
        }

        // Local Base URL override
        if let Some(local_url) = map.get("LOCAL_BASE_URL") {
            self.local.base_url = local_url.clone();
        }

        // Curated API Key override (Secret handling)
        if let Some(curated_key) = map.get("CURATED_API_KEY") {
            self.curated_api.api_key = Some(SecretString::new(curated_key));
        }

        if let Some(budget) = map.get("VERITAS_CONTEXT_BUDGET_CHARS").and_then(|s| parse_context_budget(s).ok()) {
            self.ci.context_budget_chars = Some(budget);
        }

        // Frontier Provider override
        if let Some(frontier_provider) = map.get("FRONTIER_DEFAULT_PROVIDER") {
            self.frontier.default_provider = frontier_provider.clone();
        }
    }

    /// Applies environment variable overrides using standard OS mechanisms (e.g., std::env::var).
    pub fn apply_env_overrides(&mut self) {
        // LOCAL_TIMEOUT_SECS overrides saved settings for this process only.
        // Zero or invalid values are ignored, leaving the saved timeout in effect.
        if let Some(timeout) = std::env::var("LOCAL_TIMEOUT_SECS").ok().and_then(|s| parse_local_timeout(&s).ok()) {
            self.local.timeout_secs = timeout;
        }

        // Example: Overriding frontier provider from environment
        if let Ok(provider) = std::env::var("FRONTIER_DEFAULT_PROVIDER") {
            self.frontier.default_provider = provider;
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::fs;

    // Helper to create a temporary file path and ensure cleanup
    fn setup_temp_file(content: &str) -> anyhow::Result<std::path::PathBuf> {
        let temp_dir = std::env::temp_dir();
        let path = temp_dir.join(format!("veritas_cfg_{}.toml", uuid::Uuid::new_v4()));
        // Write the file and return the path
        fs::write(&path, content)?;
        Ok(path)
    }

    // --- SecretString Tests ---

    #[test]
    fn test_secretstring_creation_and_exposure() {
        let s1 = SecretString::new("real-key");
        assert_eq!(s1.expose(), "real-key");
        
        // Test conversion from &str (which implements Into<String>)
        let _s2 = SecretString::new("another key"); 
    }

    #[test]
    fn test_secretstring_debug_and_display() {
        let s = SecretString::new("super-secret");
        assert_eq!(format!("{:?}", s), "[REDACTED]");
        assert_eq!(format!("{}", s), "[REDACTED]");
    }

    // --- Default Value Tests ---

    #[test]
    fn test_localmodelconfig_default() {
        let cfg = LocalModelConfig::default();
        assert_eq!(cfg.base_url, "http://127.0.0.1:1234/v1");
        assert_eq!(cfg.model, "google/gemma-4-e4b");
        assert_eq!(cfg.timeout_secs, 300);
    }

    #[test]
    fn test_curatedapiconfig_default() {
        let cfg = CuratedApiConfig::default();
        assert_eq!(cfg.base_url, "http://127.0.0.1:8080");
        assert!(cfg.api_key.is_none());
        assert_eq!(cfg.specialty, "rust");
    }

    #[test]
    fn test_frontierconfig_default() {
        let cfg = FrontierConfig::default();
        assert!(cfg.openai_key.is_none());
        assert!(cfg.anthropic_key.is_none());
        assert_eq!(cfg.default_provider, "openai");
    }

    #[test]
    fn test_appconfig_default() {
        let cfg = AppConfig::default();
        // Check that all components default correctly
        assert_eq!(cfg.local.model, "google/gemma-4-e4b");
        assert_eq!(cfg.curated_api.specialty, "rust");
        assert_eq!(cfg.frontier.default_provider, "openai");
    }

    // --- Parsing Tests ---

    #[test]
    fn test_from_toml_str() -> anyhow::Result<()> {
        let toml_data = r#"
            [local]
            base_url = "http://custom.local:1234/v1"
            model = "google/gemma-4-e4b"
            timeout_secs = 75

            [curated_api]
            base_url = "https://my.curated.com"
            specialty = "python"
            # api_key is omitted, should default to None

            [frontier]
            default_provider = "anthropic"
        "#;
        let config = AppConfig::from_toml_str(toml_data)?;

        assert_eq!(config.local.base_url, "http://custom.local:1234/v1");
        assert_eq!(config.local.timeout_secs, 75);
        assert_eq!(config.curated_api.specialty, "python");
        assert_eq!(config.frontier.default_provider, "anthropic");

        Ok(())
    }

    #[test]
    fn test_from_json_str() -> anyhow::Result<()> {
        let json_data = r#"
            {
                "local": {
                    "base_url": "http://json.local:1234/v1",
                    "model": "google/gemma-4-e4b",
                    "timeout_secs": 90
                },
                "curated_api": {
                    "base_url": "https://my.json.com",
                    "specialty": "javascript"
                },
                "frontier": {
                    "default_provider": "gemini"
                }
            }
        "#;
        let config = AppConfig::from_json_str(json_data)?;

        assert_eq!(config.local.base_url, "http://json.local:1234/v1");
        assert_eq!(config.local.timeout_secs, 90);
        assert_eq!(config.curated_api.specialty, "javascript");
        assert_eq!(config.frontier.default_provider, "gemini");

        Ok(())
    }

    #[test]
    fn test_load_from_file() -> anyhow::Result<()> {
        // Setup temporary file path and content
        let path = setup_temp_file(r#"
            [local]
            base_url = "http://file-loaded.local:1234/v1"

            [curated_api]
            specialty = "file-test"
        "#)?;

        // Load config from the temporary file
        let config = AppConfig::load_from_file(&path)?;

        assert_eq!(config.local.base_url, "http://file-loaded.local:1234/v1");
        assert_eq!(config.curated_api.specialty, "file-test");
        
        // Cleanup
        fs::remove_file(&path)?;

        Ok(())
    }

    #[test]
    fn test_apply_env_from_map() {
        let mut config = AppConfig::default();
        let mut env_map: HashMap<String, String> = HashMap::new();
        
        // Simulate environment variables overriding defaults/file loads
        env_map.insert("LOCAL_BASE_URL".to_string(), "http://env-override.local:1234/v1".to_string());
        env_map.insert("CURATED_API_KEY".to_string(), "super-secret-from-env".to_string());
        env_map.insert("FRONTIER_DEFAULT_PROVIDER".to_string(), "openai".to_string());

        config.apply_env_from_map(&env_map);

        assert_eq!(config.local.base_url, "http://env-override.local:1234/v1");
        // Check that the secret was wrapped correctly
        let expected_secret = SecretString::new("super-secret-from-env");
        assert!(matches!(config.curated_api.api_key, Some(s) if s == expected_secret));
        assert_eq!(config.frontier.default_provider, "openai");
    }

    #[test]
    fn test_apply_env_overrides() {
        let mut config = AppConfig::default();
        // Set a known default value first
        config.local.timeout_secs = 10; 
        
        // Simulate environment variable setting LOCAL_TIMEOUT_SECS=500
        std::env::set_var("LOCAL_TIMEOUT_SECS", "500");

        config.apply_env_overrides();

        assert_eq!(config.local.timeout_secs, 500);

        for invalid in ["0", "-1", "invalid", "1.5", ""] {
            std::env::set_var("LOCAL_TIMEOUT_SECS", invalid);
            config.apply_env_overrides();
            assert_eq!(config.local.timeout_secs, 500, "invalid override: {invalid}");
        }

        // Clean up environment variable
        std::env::remove_var("LOCAL_TIMEOUT_SECS");
    }

    #[test]
    fn test_local_timeout_default_and_toml_override() -> anyhow::Result<()> {
        assert_eq!(AppConfig::default().local.timeout_secs, 300);
        assert_eq!(AppConfig::from_toml_str("")?.local.timeout_secs, 300);
        assert_eq!(AppConfig::from_toml_str("[local]\nmodel = \"test\"")?.local.timeout_secs, 300);

        let path = setup_temp_file("[local]\ntimeout_secs = 300\n")?;
        let mut config = AppConfig::load_from_file(&path)?;
        assert_eq!(config.local.timeout_secs, 300);
        let env = HashMap::from([("LOCAL_TIMEOUT_SECS".to_string(), "45".to_string())]);
        config.apply_env_from_map(&env);
        assert_eq!(config.local.timeout_secs, 45);
        let invalid = HashMap::from([("LOCAL_TIMEOUT_SECS".to_string(), "0".to_string())]);
        config.apply_env_from_map(&invalid);
        assert_eq!(config.local.timeout_secs, 45);

        fs::write(&path, "[local]\ntimeout_secs = 0\n")?;
        assert!(AppConfig::load_from_file(&path).is_err());
        fs::remove_file(&path)?;
        Ok(())
    }

    #[test]
    fn test_local_timeout_explicit_sixty_and_environment_override() -> anyhow::Result<()> {
        let mut config = AppConfig::from_toml_str("[local]\ntimeout_secs = 60\n")?;
        assert_eq!(config.local.timeout_secs, 60);
        let env = HashMap::from([("LOCAL_TIMEOUT_SECS".to_string(), "420".to_string())]);
        config.apply_env_from_map(&env);
        assert_eq!(config.local.timeout_secs, 420);
        assert_eq!(crate::agent::AgentConfig::default().provider_timeout.as_secs(), 300);
        Ok(())
    }

    #[test]
    fn test_local_timeout_cli_set_and_validation() -> anyhow::Result<()> {
        let path = setup_temp_file("[local]\n")?;
        crate::settings::set(&path, "local.timeout_secs", "300")?;
        assert_eq!(crate::settings::get(&path, "local.timeout_secs")?, "300");
        assert_eq!(crate::settings::load_file(&path)?.local.timeout_secs, 300);
        let before = fs::read(&path)?;
        for invalid in ["0", "-5", "", "abc", "1.5", "+10", "18446744073709551616"] {
            assert!(crate::settings::set(&path, "local.timeout_secs", invalid).is_err(), "{invalid}");
            assert_eq!(fs::read(&path)?, before);
        }
        fs::remove_file(&path)?;
        Ok(())
    }

    #[test]
    fn curated_api_key_environment_fallback_and_saved_precedence() {
        let mut cfg = CuratedApiConfig::default();
        let key = cfg.resolve_api_key_with(Some("dummy-env".into())).unwrap();
        assert_eq!(key.expose(), "dummy-env");
        assert_eq!(format!("{:?}", key), "[REDACTED]");
        assert!(cfg.api_key.is_none());
        assert!(cfg.resolve_api_key_with(None).is_none());
        assert!(cfg.resolve_api_key_with(Some("  ".into())).is_none());

        for empty in ["", "  ", "[REDACTED]"] {
            cfg.api_key = Some(SecretString::new(empty));
            assert_eq!(cfg.resolve_api_key_with(Some("dummy-env".into())).unwrap().expose(), "dummy-env");
        }
        cfg.api_key = Some(SecretString::new("dummy-saved"));
        assert_eq!(cfg.resolve_api_key_with(Some("dummy-env".into())).unwrap().expose(), "dummy-saved");
    }

    #[test]
    fn context_budget_config_presets_custom_values_and_overrides() {
        let old = AppConfig::from_toml_str("[local]\ntimeout_secs = 300\n").unwrap();
        assert_eq!(old.ci.context_budget_chars, None);
        let standard = old.context_budget_with(None);
        assert_eq!((standard.total, standard.docs, standard.code, standard.local), (48_000, 12_000, 24_000, 12_000));

        let path = setup_temp_file("[local]\n").unwrap();
        assert!(crate::settings::get(&path, "ci.context_budget_chars").unwrap().parse::<usize>().is_ok());

        for (input, expected) in [
            ("standard", 48_000),
            ("high", 96_000),
            ("max", 0),
            ("0", 0),
            ("72000", 72_000),
        ] {
            crate::settings::set(&path, "ci.context_budget_chars", input).unwrap();
            let cfg = crate::settings::load_file(&path).unwrap();
            assert_eq!(cfg.ci.context_budget_chars, Some(expected));
            assert_eq!(crate::settings::get(&path, "ci.context_budget_chars").unwrap(), expected.to_string());
        }

        let before = fs::read(&path).unwrap();
        for invalid in ["", "-1", "1.5", "lots", "+20"] {
            assert!(crate::settings::set(&path, "ci.context_budget_chars", invalid).is_err());
            assert_eq!(fs::read(&path).unwrap(), before);
        }
        fs::remove_file(&path).unwrap();

        let mut cfg = AppConfig::from_toml_str("[ci]\ncontext_budget_chars = 72000\n").unwrap();
        let custom = cfg.context_budget_with(None);
        assert_eq!((custom.docs, custom.code, custom.local), (18_000, 36_000, 18_000));
        assert!(cfg.context_budget_with(Some("max")).unlimited);
        assert_eq!(cfg.context_budget_with(Some("invalid")), custom);

        cfg.ci.context_budget_chars = Some(CONTEXT_BUDGET_MAX);
        let max = cfg.context_budget_with(None);
        assert!(max.unlimited);
        assert_eq!(max.docs, usize::MAX);
        assert_eq!(max.code, usize::MAX);
        assert_eq!(max.local, usize::MAX);
        assert_eq!(cfg.context_budget_with(Some("high")).total, 96_000);
    }
}
