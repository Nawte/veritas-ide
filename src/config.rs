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
fn default_timeout_secs() -> u64 {
    120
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub transport: String,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub url: Option<String>,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        McpServerConfig {
            name: String::new(),
            transport: String::new(),
            command: None,
            args: Vec::new(),
            url: None,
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
}

impl Default for AppConfig {
    fn default() -> Self {
        AppConfig {
            local: LocalModelConfig::default(),
            curated_api: CuratedApiConfig::default(),
            frontier: FrontierConfig::default(),
            mcp_servers: Vec::new(),
            privacy: PrivacyConfig::default(),
        }
    }
}

// --- Loading Implementations ---

impl AppConfig {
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
        Ok(AppConfig::from_toml_str(&content)?)
    }

    /// Applies environment variables provided as a map, overriding existing values.
    pub fn apply_env_from_map(&mut self, map: &HashMap<String, String>) {
        // Local Base URL override
        if let Some(local_url) = map.get("LOCAL_BASE_URL") {
            self.local.base_url = local_url.clone();
        }

        // Curated API Key override (Secret handling)
        if let Some(curated_key) = map.get("CURATED_API_KEY") {
            self.curated_api.api_key = Some(SecretString::new(curated_key));
        }

        // Frontier Provider override
        if let Some(frontier_provider) = map.get("FRONTIER_DEFAULT_PROVIDER") {
            self.frontier.default_provider = frontier_provider.clone();
        }
    }

    /// Applies environment variable overrides using standard OS mechanisms (e.g., std::env::var).
    pub fn apply_env_overrides(&mut self) {
        // Example: Overriding local model timeout from environment
        if let Some(timeout) = std::env::var("LOCAL_TIMEOUT_SECS").ok().and_then(|s| s.parse::<u64>().ok()) {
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
        assert_eq!(cfg.timeout_secs, 120);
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
            timeout_secs = 60

            [curated_api]
            base_url = "https://my.curated.com"
            specialty = "python"
            # api_key is omitted, should default to None

            [frontier]
            default_provider = "anthropic"
        "#;
        let config = AppConfig::from_toml_str(toml_data)?;

        assert_eq!(config.local.base_url, "http://custom.local:1234/v1");
        assert_eq!(config.local.timeout_secs, 60);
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

        // Clean up environment variable
        std::env::remove_var("LOCAL_TIMEOUT_SECS");
    }
}
