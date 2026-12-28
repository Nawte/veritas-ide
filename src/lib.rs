pub mod agent;
pub mod agent_fallback;
pub mod edit;
pub mod output_guard;
pub mod cli;
pub mod config;
pub mod context_api;
pub mod provider;
pub mod router;
pub mod mcp;
pub mod mcp_presets;
pub mod session;
pub mod ui;
pub mod workspace;
pub mod storage;
pub mod undo;
pub mod portable;
pub mod settings;
pub mod templates;
pub mod bundle;
pub mod portable_cli;
pub mod completions;
pub mod console;
pub mod rules;
pub mod ci_arch;
pub mod feedback;
pub mod mentions;
pub mod runner;
pub mod setup;
pub mod ide_cli;

// Re-export key types and traits for external testing access
pub use crate::agent::{Agent, AgentConfig, FileEdit, StopReason};
pub use crate::cli::Cli;
pub use crate::config::{AppConfig, LocalModelConfig, FrontierConfig, McpServerConfig, PrivacyConfig};
pub use crate::context_api::{ContextApiClient, ContextPacker};
pub use crate::provider::{AiProvider, CompletionRequest, ProviderError, Message, ToolDef};
pub use crate::router::ModelRouter;
pub use crate::mcp::{McpRegistry, McpTransport};
pub use crate::session::{SessionStore, SessionEvent, EditRecord};
pub use crate::ui::Repl;
pub use crate::workspace::Workspace;

// Re-export core types used across modules
pub type Result<T> = anyhow::Result<T>;
pub type ArcDynTrait = std::sync::Arc<dyn std::any::Any + Send + Sync>;

#[cfg(test)]
mod portable_unit_tests {

    #[test]
    fn markdown_fences_contain_nested_fences() {
        let tick = char::from(96u8).to_string();
        let content = tick.repeat(4);
        let rendered = crate::storage::fence(&content, "text");
        assert!(rendered.starts_with(&tick.repeat(5)));
        assert!(rendered.ends_with(&(tick.repeat(5) + "\n")));
    }

    #[test]
    fn template_rendering_is_single_pass() {
        let mut vars = std::collections::BTreeMap::new();
        vars.insert("a".to_string(), "{{b}}".to_string());
        assert_eq!(crate::templates::render("x {{ a }} y", &vars).unwrap(), "x {{b}} y");
        assert!(crate::templates::render("{{missing}}", &vars).is_err());
    }

    #[test]
    fn keyboard_shortcuts_map_to_commands() {
        use crate::console::{shortcut, Key};
        assert_eq!(shortcut(&Key::Control('s')), Some("/save"));
        assert_eq!(shortcut(&Key::Control('e')), Some("/export"));
        assert_eq!(shortcut(&Key::Control('g')), Some("/help"));
        assert_eq!(shortcut(&Key::F1), Some("/help"));
        assert_eq!(shortcut(&Key::Control('t')), Some("/status"));
        assert_eq!(shortcut(&Key::Char('s')), None);
    }

    #[test]
    fn imported_null_and_missing_secrets_preserve_local_values() {
        let mut current = crate::config::AppConfig::default();
        current.curated_api.api_key = Some(crate::config::SecretString::new("dummy-local"));
        for incoming in [
            serde_json::json!({}),
            serde_json::json!({"curated_api":{"api_key":null}}),
            serde_json::json!({"curated_api":{"api_key":""}}),
            serde_json::json!({"curated_api":{"api_key":"[REDACTED]"}}),
        ] {
            for merge in [false, true] {
                let result = crate::settings::prepare_import(&current, incoming.clone(), merge).unwrap();
                assert_eq!(result.curated_api.api_key.unwrap().expose(), "dummy-local");
            }
        }
    }
}
