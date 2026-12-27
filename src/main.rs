use veritas_ide::{agent, cli, config, mcp, session, ui, workspace};

use anyhow::{anyhow, bail, Result};
use clap::Parser;
use veritas_ide::provider::{AiProvider, CompletionRequest, Message};
use workspace::Workspace;

#[tokio::main]
async fn main() -> Result<()> {
    let result = run_main().await;
    veritas_ide::feedback::flush();
    result
}

fn report_cli_outcome(root: &std::path::Path, cfg: &config::AppConfig, result: &Result<String>, hint: &str) {
    if !cfg.privacy.data_sharing {
        return;
    }
    match result {
        Ok(answer) if !answer.trim().is_empty() => {
            veritas_ide::feedback::report(root, cfg, true, "", hint, true);
        }
        Ok(_) => veritas_ide::feedback::report(root, cfg, false, "empty response", hint, true),
        Err(e) => {
            let category = veritas_ide::feedback::sanitize_reason(false, &format!("{:#}", e));
            let reason = if category == "unspecified_failure" { "model_error" } else { category };
            veritas_ide::feedback::report(root, cfg, false, reason, hint, true);
        }
    }
}

async fn run_main() -> Result<()> {
    if veritas_ide::mcp_presets::run_from_cli()? {
        return Ok(());
    }
    if veritas_ide::portable_cli::run_from_cli()? {
        return Ok(());
    }
    if veritas_ide::ide_cli::run_from_cli().await? {
        return Ok(());
    }

    let args: Vec<String> = std::env::args().skip(1).collect();

    if let Some(first) = args.first().map(String::as_str) {
        if matches!(first, "sessions" | "agent")
            && args.len() == 2
            && matches!(args[1].as_str(), "--help" | "-h")
        {
            if first == "sessions" {
                println!("Usage: veritas-ide sessions [list|new|show ID|resume ID \"prompt\"] [--workspace PATH]");
            } else {
                println!("Usage: veritas-ide agent \"prompt\" [--workspace PATH] [--config FILE] [--allow-write] [--allow-shell] [--allow-mcp] [--dry-run]");
            }
            return Ok(());
        }
    }

    if std::env::args_os().skip(1).any(|arg| arg == "repl") {
        if let Ok(parsed) = cli::Cli::try_parse() {
            match parsed.command {
                cli::Commands::Repl => return ui::run_cli(&parsed).await,
                _ => {}
            }
        }
    }
    if session::run_from_cli().await? {
        return Ok(());
    }

    if agent::run_from_cli().await? {
        return Ok(());
    }

    if !args.is_empty() {
        let parsed = match cli::Cli::try_parse() {
            Ok(parsed) => parsed,
            Err(error) => {
                let help = error.kind() == clap::error::ErrorKind::DisplayHelp;
                if help {
                    error.print()?;
                    println!();
                    println!("Additional commands:");
                    println!("  agent     Run the coding agent (veritas-ide agent --help)");
                    println!("  sessions  Manage saved sessions (veritas-ide sessions --help)");
                    println!("  config    View, edit, export, and import configuration");
                    println!("  templates Manage reusable prompt templates");
                    println!("  undo      List or roll back file edits");
                    println!("  export-all  Back up sessions, templates, and configuration");
                    println!("  import-all  Restore a full backup");
                    println!("  completions Generate shell completions");
                    println!("  setup     Interactive first-run setup wizard (provider & privacy/data-sharing)");
                    println!("  discover  Auto-probe all major free local LLM servers (LM Studio, Ollama, Jan, etc.)");
                    println!("  escalate  Escalate a task or error to the Frontier COO / Senior Developer");
                    println!("  rules     View or initialize .veritasrules and .veritasignore");
                    println!("  run       Run a workspace command and capture output for /fix and @errors");
                    println!("  git       Git helpers (status, diff, log, commit-msg)");
                    println!("  checkpoint Save, list, or restore named workspace checkpoints");
                    println!("  privacy   View or toggle opt-in data sharing (default OFF)");
                    println!("  ci        Inspect the 7-layer Continual Intelligence architecture");
                    println!();
                    println!("Configuration: <workspace>/.veritas/config.toml, or set VERITAS_CONFIG to a TOML configuration file.");
                    return Ok(());
                }
                error.exit();
            }
        };
        return run_command(&parsed).await;
    }

    // Preserve the original behavior when launched without arguments.
    println!("Veritas IDE running...");
    list_mcp_from_env().await
}

async fn list_mcp_from_env() -> Result<()> {
    if let Ok(command) = std::env::var("VERITAS_MCP_COMMAND") {
        let args: Vec<String> = match std::env::var("VERITAS_MCP_ARGS") {
            Ok(raw) => serde_json::from_str(&raw)
                .map_err(|e| anyhow!("VERITAS_MCP_ARGS must be a JSON array of strings: {}", e))?,
            Err(std::env::VarError::NotPresent) => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        let manager = mcp::McpManager::spawn(&command, &args)?;
        let result = async {
            manager.connect().await?;
            manager.get_tools().await
        }
        .await;
        let shutdown = manager.shutdown().await;
        let tools = result?;
        shutdown?;
        println!("{}", serde_json::to_string_pretty(&tools)?);
    }
    Ok(())
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn load_config(cli: &cli::Cli) -> Result<config::AppConfig> {
    let mut cfg = veritas_ide::settings::load_runtime(&cli.workspace)?;
    cfg.apply_env_overrides();
    if let Some(url) = env_nonempty("LOCAL_BASE_URL") {
        cfg.local.base_url = url;
    }
    if let Some(model) = env_nonempty("LOCAL_MODEL") {
        cfg.local.model = model;
    }
    for (slot, names) in [
        (&mut cfg.frontier.openai_key, &["OPENAI_API_KEY"][..]),
        (&mut cfg.frontier.anthropic_key, &["ANTHROPIC_API_KEY"][..]),
        (&mut cfg.frontier.xai_key, &["XAI_API_KEY"][..]),
        (
            &mut cfg.frontier.gemini_key,
            &["GEMINI_API_KEY", "GOOGLE_API_KEY"][..],
        ),
    ] {
        if slot.is_none() {
            if let Some(key) = names.iter().find_map(|name| env_nonempty(name)) {
                *slot = Some(config::SecretString::new(key));
            }
        }
    }
    Ok(cfg)
}

fn selected_provider(
    parsed: &cli::Cli,
    cfg: &config::AppConfig,
) -> Result<(Box<dyn AiProvider>, String)> {
    use veritas_ide::provider::{frontier, local::LocalOpenAiProvider};
    if !parsed.frontier {
        return Ok((
            Box::new(LocalOpenAiProvider::new(&cfg.local)),
            cfg.local.model.clone(),
        ));
    }
    let (provider, default_model): (Box<dyn AiProvider>, &str) =
        match cfg.frontier.default_provider.to_ascii_lowercase().as_str() {
            "openai" => (
                Box::new(frontier::OpenAIProvider::new(&cfg.frontier)),
                "gpt-4o",
            ),
            "anthropic" => (
                Box::new(frontier::AnthropicProvider::new(&cfg.frontier)),
                "claude-sonnet-4-5",
            ),
            "xai" => (
                Box::new(frontier::XaiProvider::new(&cfg.frontier)),
                "grok-4",
            ),
            "gemini" => (
                Box::new(frontier::GeminiProvider::new(&cfg.frontier)),
                "gemini-2.5-pro",
            ),
            other => bail!(
                "Unknown frontier provider '{}'; choose openai, anthropic, xai, or gemini",
                other
            ),
        };
    let model = env_nonempty("VERITAS_FRONTIER_MODEL").unwrap_or_else(|| default_model.to_string());
    Ok((provider, model))
}

async fn ask(
    provider: &dyn AiProvider,
    model: &str,
    system: &str,
    prompt: String,
) -> Result<String> {
    let request = CompletionRequest {
        model: model.to_string(),
        messages: vec![Message::system(system), Message::user(prompt)],
        tools: Vec::new(),
        temperature: Some(0.2),
        max_tokens: Some(4096),
    };
    let response = provider.complete(&request).await?;
    Ok(response.content)
}

async fn run_command(parsed: &cli::Cli) -> Result<()> {
    match &parsed.command {
        cli::Commands::Status => {
            let cfg = load_config(parsed)?;
            let ws = Workspace::new(&parsed.workspace)?;
            let files = ws.list_files()?;
            let configured = |key: &Option<config::SecretString>| {
                key.as_ref()
                    .map(|k| !k.expose().is_empty())
                    .unwrap_or(false)
            };
            let status = serde_json::json!({
                "name": "Veritas IDE",
                "version": env!("CARGO_PKG_VERSION"),
                "workspace": parsed.workspace.canonicalize()?,
                "workspace_files": files.len(),
                "local_base_url": cfg.local.base_url,
                "local_model": cfg.local.model,
                "local_timeout_secs": cfg.local.timeout_secs,
                "local_timeout_default_secs": veritas_ide::config::DEFAULT_LOCAL_TIMEOUT_SECS,
                "local_timeout_help": "Local model timeout defaults to 60 seconds. Adjust for slower or faster hardware with: veritas-ide config set local.timeout_secs <seconds>. LOCAL_TIMEOUT_SECS overrides it for the current session.",
                "frontier_default_provider": cfg.frontier.default_provider,
                "frontier_credentials_configured": {
                    "openai": configured(&cfg.frontier.openai_key),
                    "anthropic": configured(&cfg.frontier.anthropic_key),
                    "xai": configured(&cfg.frontier.xai_key),
                    "gemini": configured(&cfg.frontier.gemini_key)
                },
                "configured_mcp_servers": cfg.mcp_servers.iter().filter(|s| s.enabled).map(|s| s.name.clone()).collect::<Vec<_>>(),
                "enabled_mcp_server_count": cfg.mcp_servers.iter().filter(|s| s.enabled).count(),
                "disabled_mcp_servers": cfg.mcp_servers.iter().filter(|s| !s.enabled).map(|s| s.name.clone()).collect::<Vec<_>>(),
                "curated_api": {
                    "enabled": cfg.curated_api.enabled,
                    "base_url": cfg.curated_api.base_url,
                    "specialty": cfg.curated_api.specialty
                },
                "privacy": {
                    "data_sharing": cfg.privacy.data_sharing,
                    "setup_completed": cfg.privacy.setup_completed,
                    "telemetry": false
                },
                "ci_architecture": if cfg.privacy.data_sharing {
                    "Veritas CI (ON)"
                } else {
                    "Direct / Bypassed (data sharing OFF)"
                },
                "roles": {
                    "primary_programmer": {
                        "role": "local",
                        "model": cfg.local.model,
                        "base_url": cfg.local.base_url
                    },
                    "coo_senior_developer": {
                        "role": "frontier",
                        "provider": cfg.frontier.default_provider,
                        "configured": veritas_ide::ide_cli::frontier_provider_configured(&cfg)
                    }
                }
            });
            let mut status = status;
            if !veritas_ide::feedback::has_curated_key(&cfg) {
                status["starter_pack"] = serde_json::json!({
                    "description": "Veritas IDE is free and open-source. Start with a 7-day free trial with 100 free Curated Knowledge Pack API calls before buying the $10 one-time Starter Pack. After the trial, the $10 one-time Starter Pack includes $5 of Curated Knowledge Pack API credit (1,000 pulls, or 2,000 pulls when opt-in Data Sharing is ON).",
                    "trial_days": 7,
                    "trial_free_calls": 100,
                    "purchase_url": veritas_ide::feedback::STARTER_PACK_URL
                });
            }
            println!("{}", serde_json::to_string_pretty(&status)?);
        }
        cli::Commands::Models { discover } => {
            if *discover {
                let servers = veritas_ide::setup::discover_local_servers().await;
                println!("{}", veritas_ide::setup::format_discovered_servers(&servers));
                return Ok(());
            }
            let cfg = load_config(parsed)?;
            let (provider, _) = selected_provider(parsed, &cfg)?;
            for model in provider.list_models().await? {
                println!("{}", model);
            }
        }
        cli::Commands::Chat { prompt } => {
            let cfg = load_config(parsed)?;
            let (provider, model) = selected_provider(parsed, &cfg)?;
            let root = parsed.workspace.canonicalize().unwrap_or_else(|_| parsed.workspace.clone());
            let resolved = veritas_ide::mentions::resolve_mentions(&root, prompt).unwrap_or_default();
            let mentions_block = resolved.format_context();
            let (system, user_prompt) = if cfg.privacy.data_sharing {
                let project_rules = veritas_ide::rules::load_rules(&root).unwrap_or_default();
                let last_err = veritas_ide::runner::load_last_run(&root)
                    .ok()
                    .flatten()
                    .filter(|r| r.exit_code != 0)
                    .map(|r| veritas_ide::runner::format_run_record(&r));
                match veritas_ide::ci_arch::build_turn_context(
                    &root,
                    &cfg,
                    prompt,
                    &project_rules,
                    if mentions_block.is_empty() { None } else { Some(mentions_block.as_str()) },
                    last_err.as_deref(),
                    None,
                )? {
                    veritas_ide::ci_arch::CiOutcome::Active(ci) => (
                        format!("{}

You are Veritas IDE, a helpful coding assistant.", ci.system_block),
                        prompt.clone(),
                    ),
                    veritas_ide::ci_arch::CiOutcome::Bypassed => (
                        "You are Veritas IDE, a helpful coding assistant.".to_string(),
                        prompt.clone(),
                    ),
                }
            } else {
                let final_user = if mentions_block.is_empty() {
                    prompt.clone()
                } else {
                    format!("{}

[Attached @ mentions]
{}", prompt, mentions_block)
                };
                ("You are Veritas IDE, a helpful coding assistant.".to_string(), final_user)
            };
            let answer = ask(provider.as_ref(), &model, &system, user_prompt).await;
            report_cli_outcome(&root, &cfg, &answer, prompt);
            println!("{}", answer?);
        }
        cli::Commands::Edit { file, instruction } => {
            let cfg = load_config(parsed)?;
            let root = parsed.workspace.canonicalize()?;
            let ws = Workspace::new(&root)?;
            let path = agent::checked_path(&root, file)?;
            let before = std::fs::read_to_string(&path)?;
            let (provider, model) = selected_provider(parsed, &cfg)?;
            let after = ask(
                provider.as_ref(),
                &model,
                "Edit the supplied file according to the instruction. Return only the complete updated file content, without Markdown fences or explanations.",
                format!("File: {}\nInstruction: {}\n\nCurrent content:\n{}", file, instruction, before),
            )
            .await;
            report_cli_outcome(&root, &cfg, &after, file);
            let after = after?;
            if after.is_empty() {
                bail!("The model returned an empty file; no changes were written");
            }
            println!("{}", Workspace::unified_diff(&before, &after, file));
            if std::env::var("VERITAS_ALLOW_WRITE").as_deref() == Ok("1") {
                if std::fs::read_to_string(&path)? != before {
                    bail!("The file changed while the edit was being generated; no changes were written");
                }
                ws.write_atomic_with_backup(file, &after)?;
                println!("Applied edit to {}", file);
            } else {
                println!("Preview only. Set VERITAS_ALLOW_WRITE=1 to apply the edit.");
            }
        }
        cli::Commands::Mcp { action } => {
            if action == "list" && std::env::var_os("VERITAS_MCP_COMMAND").is_some() {
                return list_mcp_from_env().await;
            }
            if action != "tools" {
                bail!("Usage: veritas-ide mcp [list|presets|tools|enable <name>|disable <name>]");
            }
            if std::env::var_os("VERITAS_MCP_COMMAND").is_some() {
                return list_mcp_from_env().await;
            }
            let cfg = load_config(parsed)?;
            if !cfg.mcp_servers.iter().any(|s| s.enabled) {
                println!("[]");
                return Ok(());
            }
            let registry = mcp::McpRegistry::new();
            let result = async {
                for server in &cfg.mcp_servers {
                    registry.connect_config(server).await?;
                }
                registry.refresh_tools().await
            }
            .await;
            let shutdown = registry.shutdown().await;
            let tools = result?;
            shutdown?;
            println!("{}", serde_json::to_string_pretty(&tools)?);
        }
        cli::Commands::Repl => ui::run_cli(parsed).await?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use veritas_ide::context_api::{ContextApiClient, ContextPacker};
    use std::env;
    use std::fs;
    use std::path::PathBuf;
    use uuid::Uuid;
    // Import provider components for testing
    use veritas_ide::provider::{AiProvider, CompletionRequest, ProviderError};

    // Helper function to create a mock API client for testing purposes
    fn setup_mock_client() -> ContextApiClient {
        // Using non-live port 1 instead of localhost:8080
        let base_url = String::from("http://127.0.0.1:1");
        ContextApiClient::new(base_url, None)
    }

    #[tokio::test]
    async fn test_load_config_flow() -> Result<()> {
        // Use a unique temporary directory for testing
        let temp_dir = env::temp_dir().join(format!("veritas_test_config_{}", Uuid::new_v4()));
        fs::create_dir_all(&temp_dir)?;

        // Initialize Workspace using the temporary path
        let ws = Workspace::new(std::path::Path::new(&temp_dir))?;

        // Simulate loading a config file path within the workspace root
        let test_path = "data/test.toml";
        ws.write_atomic_with_backup(test_path, "[cfg]\nkey=value")?;

        // Test list files functionality (read-only check)
        let files = ws.list_files()?;
        assert!(files.contains(&PathBuf::from("data/test.toml")));

        // Cleanup
        fs::remove_dir_all(&temp_dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_api_client_flow() -> Result<()> {
        let client = setup_mock_client();

        // Since we are mocking the network, we just ensure the call structure works.
        let health_result = client.health().await;

        if let Err(e) = &health_result {
            println!(
                "Warning: Health check failed as expected in test environment: {}",
                e
            );
        }

        let query_result = client.query("Rust", "async programming").await;
        if let Err(e) = &query_result {
            println!(
                "Warning: Query check failed as expected in test environment: {}",
                e
            );
        }

        Ok(())
    }

    #[test]
    fn test_context_packer() {
        let packer = ContextPacker::new(100, 50, 50);
        let snippets = vec![("FileA".to_string(), "content A".to_string())];
        let doc = "D".repeat(100); // Long document context
        let code = "C".repeat(100); // Long code context

        // Test 1: Basic packing and truncation check
        let packed = packer.pack(&snippets, &doc, &code);
        assert!(packed.len() > 50 && packed.len() <= 100);

        // Test 2: Minimal space test (Total limit is very small)
        let tight_packer = ContextPacker::new(10, 5, 5);
        let doc_tight = "D".repeat(50);
        let code_tight = "C".repeat(50);

        // Only the first few characters should remain due to total limit of 10.
        let packed_tight = tight_packer.pack(&snippets, &doc_tight, &code_tight);
        assert!(packed_tight.len() <= 10);
    }
}
