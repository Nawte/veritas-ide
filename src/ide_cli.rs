//! CLI dispatcher for Cursor-parity IDE commands, privacy/CI inspection, and first-run setup.
use anyhow::{bail, ensure, Result};
use clap::{Parser, Subcommand};
use std::io;
use std::path::{Path, PathBuf};

use crate::ci_arch;
use crate::config::AppConfig;
use crate::provider::{AiProvider, CompletionRequest, Message};
use crate::rules;
use crate::runner;
use crate::settings;
use crate::setup::{self, SetupOptions};

#[derive(Parser, Debug)]
#[command(name = "veritas-ide", version, about = "A sophisticated local-first AI IDE.")]
pub struct IdeCli {
    /// Root directory for the workspace (default: current directory)
    #[arg(short = 'w', long, global = true, default_value = ".")]
    pub workspace: PathBuf,

    /// Use configured frontier provider instead of local provider when applicable
    #[arg(long, global = true)]
    pub frontier: bool,

    #[command(subcommand)]
    pub command: IdeCommand,
}

#[derive(Subcommand, Debug)]
pub enum IdeCommand {
    /// View or initialize project rules (.veritasrules and .veritas/rules/*.md).
    Rules {
        #[command(subcommand)]
        command: Option<RulesCommand>,
    },
    /// Run a workspace shell command, capture output, and save it for /fix and @errors.
    Run {
        #[arg(required = true, num_args = 1..)]
        command: Vec<String>,
    },
    /// Fast workspace git helpers (status, diff, log, AI commit-msg draft).
    Git {
        #[command(subcommand)]
        command: GitCommand,
    },
    /// Save, list, or restore named workspace checkpoints.
    Checkpoint {
        #[command(subcommand)]
        command: CheckpointCommand,
    },
    /// Inspect or toggle privacy and opt-in data sharing (default: OFF).
    Privacy {
        #[command(subcommand)]
        command: Option<PrivacyCommand>,
    },
    /// Inspect or update the 7-layer Continual Intelligence architecture (active when data sharing is ON).
    Ci {
        #[command(subcommand)]
        command: Option<CiCommand>,
    },
    /// Auto-probe all major free local LLM servers (LM Studio, Ollama, Jan, GPT4All, llama.cpp, etc.).
    Discover,
    /// Escalate a task or error to the configured Frontier COO / Senior Developer model.
    Escalate {
        #[arg(required = true, num_args = 1..)]
        prompt: Vec<String>,
    },
    /// Run the interactive first-run setup wizard.
    Setup {
        /// Save to global user config (%APPDATA%\VeritasIDE\config.toml)
        #[arg(long)]
        global: bool,
        /// Write defaults without prompting
        #[arg(long)]
        non_interactive: bool,
        /// Alias for --non-interactive
        #[arg(long)]
        defaults: bool,
        /// Skip probing local LM Studio endpoint during setup
        #[arg(long)]
        skip_probe: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum RulesCommand {
    /// Show all discovered project rules.
    Show,
    /// Initialize starter .veritasrules, .veritas/rules/, and .veritasignore.
    Init,
    /// List discovered rule files.
    List,
}

#[derive(Subcommand, Debug)]
pub enum GitCommand {
    /// Show concise git status.
    Status,
    /// Show git diff (pass --staged for cached diff).
    Diff {
        #[arg(long)]
        staged: bool,
    },
    /// Show recent commits.
    Log {
        #[arg(short = 'n', long, default_value_t = 10)]
        limit: usize,
    },
    /// Draft a commit message from staged changes using the active model (never auto-commits).
    CommitMsg,
}

#[derive(Subcommand, Debug)]
pub enum CheckpointCommand {
    /// Save a named snapshot of non-ignored workspace files.
    Save { name: String },
    /// List saved checkpoints.
    List,
    /// Restore workspace files from a named checkpoint (with automatic undo backups).
    Restore { name: String },
}

#[derive(Subcommand, Debug)]
pub enum PrivacyCommand {
    /// Show current privacy, telemetry, and data-sharing / CI architecture status.
    Status,
    /// Turn optional data sharing (and Veritas CI architecture) on or off.
    DataSharing {
        /// on or off
        state: String,
        /// Update global user config instead of workspace config
        #[arg(long)]
        global: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum CiCommand {
    /// Show status of all 7 Continual Intelligence layers.
    Status,
    /// View or add Local Memory Palace entries.
    Palace {
        #[command(subcommand)]
        action: Option<PalaceAction>,
    },
    /// View or add Pattern Sovereignty entries.
    Patterns {
        #[command(subcommand)]
        action: Option<PatternAction>,
    },
    /// View Metacognition lessons learned from /run and /fix.
    Lessons,
}

#[derive(Subcommand, Debug)]
pub enum PalaceAction {
    /// Add a Memory Palace entry to a room (Architecture, Decisions, Failures, Conventions, Goals).
    Add {
        room: String,
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
        #[arg(long)]
        walked: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum PatternAction {
    /// Record a workspace pattern (unverified by default unless --walked is passed).
    Add {
        name: String,
        #[arg(required = true, num_args = 1..)]
        description: Vec<String>,
        #[arg(long)]
        walked: bool,
    },
}

fn first_subcommand(args: &[String]) -> Option<&str> {
    let mut i = 1;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--workspace" || arg == "-w" {
            i += 2;
            continue;
        }
        if arg.starts_with("--workspace=") || arg == "--frontier" {
            i += 1;
            continue;
        }
        if arg.starts_with('-') {
            return None;
        }
        return Some(arg);
    }
    None
}

fn config_target(root: &Path, global: bool) -> Result<PathBuf> {
    if global {
        if let Some(p) = settings::global_config_path() {
            return Ok(p);
        }
    }
    settings::config_path(root)
}

fn parse_toggle(state: &str) -> Result<bool> {
    match state.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" => Ok(true),
        "off" | "false" | "0" | "no" => Ok(false),
        other => bail!("Expected 'on' or 'off', got '{}'", other),
    }
}

pub fn format_privacy_status(cfg: &AppConfig) -> String {
    format!(
        "Privacy & Architecture Status\n\
         - Telemetry            : OFF (permanently disabled)\n\
         - Data Sharing         : {} (opt-in; default OFF)\n\
         - Data Boundary        : Outcome signal only: success/failure + reason. Never sends your code, prompts, project content, file paths, or personal details.\n\
         - CI Architecture      : {}\n\
         - Curated Knowledge API: {} (header X-Data-Share-Opt-In: {})\n\
         - Setup Completed      : {}",
        if cfg.privacy.data_sharing { "ON" } else { "OFF" },
        if cfg.privacy.data_sharing {
            "Veritas CI (ON — 7-layer stack active)"
        } else {
            "Direct / Bypassed (data sharing OFF — nothing leaves your machine)"
        },
        if cfg.curated_api.enabled {
            format!("ON ({})", cfg.curated_api.base_url)
        } else {
            "OFF".to_string()
        },
        if cfg.privacy.data_sharing { "true" } else { "false" },
        if cfg.privacy.setup_completed { "yes" } else { "no" }
    )
}

pub fn frontier_provider_configured(cfg: &AppConfig) -> bool {
    let slot = match cfg.frontier.default_provider.to_ascii_lowercase().as_str() {
        "openai" => &cfg.frontier.openai_key,
        "anthropic" => &cfg.frontier.anthropic_key,
        "xai" => &cfg.frontier.xai_key,
        "gemini" => &cfg.frontier.gemini_key,
        _ => return false,
    };
    slot.as_ref().map(|k| !k.expose().trim().is_empty()).unwrap_or(false)
}

pub fn format_roles_summary(cfg: &AppConfig) -> String {
    format!(
        "Primary Programmer     : local ({} @ {})\nCOO / Senior Developer : frontier ({}, {})",
        cfg.local.model,
        cfg.local.base_url,
        cfg.frontier.default_provider,
        if frontier_provider_configured(cfg) { "configured" } else { "not configured" }
    )
}

/// Runs a COO / Senior Developer escalation using the supplied provider (testable with mock providers).
/// Automatically attaches the last /run failure output if present, and records a Metacognition lesson
/// when privacy.data_sharing == true (CI Architecture ON) so the local Primary Programmer learns from it.
pub async fn run_senior_dev_escalation_with_provider(
    root: &Path,
    cfg: &AppConfig,
    provider: &dyn AiProvider,
    model: &str,
    prompt: &str,
) -> Result<String> {
    let mut full_prompt = prompt.trim().to_string();
    if let Some(last) = runner::load_last_run(root).ok().flatten().filter(|r| r.exit_code != 0) {
        full_prompt.push_str(&format!(
            "\n\n[Latest failing /run output]\n{}",
            runner::format_run_record(&last).chars().take(2500).collect::<String>()
        ));
    }
    ensure!(
        !full_prompt.is_empty(),
        "Provide a prompt for /senior-dev (or run a command with /run first so there is a failure to review)."
    );

    let system = "You are the COO & Senior Developer reviewing work escalated from the local Primary Programmer in Veritas IDE.                   Diagnose the root cause concisely, give a verified minimal fix, and state the key rule or takeaway so the Primary Programmer avoids repeating the mistake.";
    let req = CompletionRequest {
        model: model.to_string(),
        messages: vec![Message::system(system), Message::user(full_prompt)],
        tools: Vec::new(),
        temperature: Some(0.2),
        max_tokens: Some(2048),
    };
    let resp = provider.complete(&req).await?;
    let reply = resp.content.trim().to_string();

    if cfg.privacy.data_sharing && !reply.is_empty() {
        let takeaway: String = reply.chars().take(320).collect();
        let _ = ci_arch::add_lesson(
            root,
            "escalation:senior-dev",
            &format!("Senior Dev correction: {}", takeaway.replace('\n', " ")),
            true,
        );
    }

    Ok(reply)
}

/// Escalates to the configured Frontier COO / Senior Developer provider.
pub async fn run_senior_dev_escalation(root: &Path, cfg: &AppConfig, prompt: &str) -> Result<String> {
    ensure!(
        frontier_provider_configured(cfg),
        "No Frontier COO / Senior Developer API key configured for '{}'. Set frontier.{}_key via 'veritas-ide config set frontier.{}_key <KEY>' or run 'veritas-ide setup'.",
        cfg.frontier.default_provider,
        cfg.frontier.default_provider,
        cfg.frontier.default_provider
    );
    let (provider, model) = build_provider(true, cfg)?;
    run_senior_dev_escalation_with_provider(root, cfg, provider.as_ref(), &model, prompt).await
}

fn build_provider(frontier_flag: bool, cfg: &AppConfig) -> Result<(Box<dyn AiProvider>, String)> {
    use crate::provider::{frontier, local::LocalOpenAiProvider};
    if !frontier_flag {
        return Ok((
            Box::new(LocalOpenAiProvider::new(&cfg.local)),
            cfg.local.model.clone(),
        ));
    }
    let (p, default_model): (Box<dyn AiProvider>, &str) =
        match cfg.frontier.default_provider.to_ascii_lowercase().as_str() {
            "openai" => (Box::new(frontier::OpenAIProvider::new(&cfg.frontier)), "gpt-4o"),
            "anthropic" => (Box::new(frontier::AnthropicProvider::new(&cfg.frontier)), "claude-sonnet-4-5"),
            "xai" => (Box::new(frontier::XaiProvider::new(&cfg.frontier)), "grok-4"),
            "gemini" => (Box::new(frontier::GeminiProvider::new(&cfg.frontier)), "gemini-2.5-pro"),
            other => bail!("Unknown frontier provider '{}'", other),
        };
    let model = std::env::var("VERITAS_FRONTIER_MODEL")
        .ok()
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| default_model.to_string());
    Ok((p, model))
}

pub async fn run_from_cli() -> Result<bool> {
    let args: Vec<String> = std::env::args().collect();
    let Some(sub) = first_subcommand(&args) else {
        return Ok(false);
    };
    if !matches!(sub, "rules" | "run" | "git" | "checkpoint" | "privacy" | "ci" | "setup" | "discover" | "escalate") {
        return Ok(false);
    }

    let cli = IdeCli::parse_from(args);
    let root = cli.workspace.canonicalize().unwrap_or_else(|_| cli.workspace.clone());

    match cli.command {
        IdeCommand::Rules { command } => match command.unwrap_or(RulesCommand::Show) {
            RulesCommand::Init => {
                println!("{}", rules::init_rules(&root)?);
            }
            RulesCommand::List => {
                let list = rules::load_rules(&root)?;
                if list.is_empty() {
                    println!("No project rules found. Run 'veritas-ide rules init' to create .veritasrules.");
                } else {
                    for r in list {
                        println!("{}", r.label);
                    }
                }
            }
            RulesCommand::Show => {
                let list = rules::load_rules(&root)?;
                if list.is_empty() {
                    println!("No project rules found. Run 'veritas-ide rules init' to create .veritasrules.");
                } else {
                    println!("{}", rules::format_rules(&list));
                }
            }
        },
        IdeCommand::Run { command } => {
            let cmd = command.join(" ");
            let mut cfg = settings::load_runtime(&root)?;
            settings::apply_runtime_env(&mut cfg);
            let rec = runner::run_workspace_command(&root, &cmd)?;
            let combined = format!("{}\n{}", rec.stdout, rec.stderr);
            let _ = ci_arch::record_run_outcome(&root, &cfg, &cmd, rec.exit_code, &combined);
            println!("{}", runner::format_run_record(&rec));
            if rec.exit_code != 0 {
                crate::feedback::flush();
                std::process::exit(rec.exit_code);
            }
        }
        IdeCommand::Git { command } => match command {
            GitCommand::Status => println!("{}", runner::git_status(&root)?.trim_end()),
            GitCommand::Diff { staged } => println!("{}", runner::git_diff(&root, staged)?.trim_end()),
            GitCommand::Log { limit } => println!("{}", runner::git_log(&root, limit)?.trim_end()),
            GitCommand::CommitMsg => {
                let prompt = runner::git_commit_msg_prompt(&root)?;
                let mut cfg = settings::load_runtime(&root)?;
                settings::apply_runtime_env(&mut cfg);
                let (provider, model) = build_provider(cli.frontier, &cfg)?;
                let req = CompletionRequest {
                    model,
                    messages: vec![
                        Message::system("You draft concise, accurate Git commit messages from diffs."),
                        Message::user(prompt),
                    ],
                    tools: Vec::new(),
                    temperature: Some(0.2),
                    max_tokens: Some(300),
                };
                let resp = provider.complete(&req).await?;
                println!("{}", resp.content.trim());
                println!("\n(Draft only — nothing was committed.)");
            }
        },
        IdeCommand::Checkpoint { command } => match command {
            CheckpointCommand::Save { name } => {
                let m = runner::checkpoint_save(&root, &name)?;
                println!("Saved checkpoint '{}' ({} files).", m.name, m.files.len());
            }
            CheckpointCommand::List => {
                let list = runner::checkpoint_list(&root)?;
                if list.is_empty() {
                    println!("No checkpoints saved.");
                } else {
                    for m in list {
                        println!("{}  ({} files, {})", m.name, m.files.len(), m.created_at);
                    }
                }
            }
            CheckpointCommand::Restore { name } => {
                let n = runner::checkpoint_restore(&root, &name)?;
                println!("Restored {} files from checkpoint '{}'.", n, name);
            }
        },
        IdeCommand::Privacy { command } => match command.unwrap_or(PrivacyCommand::Status) {
            PrivacyCommand::Status => {
                let cfg = settings::load_runtime(&root)?;
                println!("{}", format_privacy_status(&cfg));
            }
            PrivacyCommand::DataSharing { state, global } => {
                let on = parse_toggle(&state)?;
                let path = config_target(&root, global)?;
                // Inherit the active global settings when creating the first workspace config.
                let mut cfg = if !global && !path.exists() {
                    settings::load_runtime(&root)?
                } else {
                    settings::load_stored(&path)?
                };
                cfg.privacy.data_sharing = on;
                cfg.privacy.telemetry = false;
                settings::save(&path, &cfg)?;
                if !on {
                    crate::feedback::cancel_pending(&root);
                }
                println!(
                    "Data sharing is now {} ({}) — saved to {}",
                    if on { "ON" } else { "OFF" },
                    ci_arch::status_badge(&cfg),
                    path.display()
                );
            }
        },
        IdeCommand::Ci { command } => {
            let cfg = settings::load_runtime(&root)?;
            match command.unwrap_or(CiCommand::Status) {
                CiCommand::Status => println!("{}", ci_arch::format_status(&root, &cfg)?),
                CiCommand::Palace { action } => match action {
                    None => println!("{}", ci_arch::format_palace(&root, &cfg)?),
                    Some(PalaceAction::Add { room, text, walked }) => {
                        ensure!(
                            cfg.privacy.data_sharing,
                            "CI Architecture is BYPASSED (data sharing is OFF). Enable with: veritas-ide privacy data-sharing on"
                        );
                        let entry = ci_arch::add_palace_entry(&root, &room, &text.join(" "), Vec::new(), walked)?;
                        println!("Added Memory Palace entry [{}] in room '{}'.", entry.id, entry.room);
                    }
                },
                CiCommand::Patterns { action } => match action {
                    None => println!("{}", ci_arch::format_patterns(&root, &cfg)?),
                    Some(PatternAction::Add { name, description, walked }) => {
                        ensure!(
                            cfg.privacy.data_sharing,
                            "CI Architecture is BYPASSED (data sharing is OFF). Enable with: veritas-ide privacy data-sharing on"
                        );
                        let pat = ci_arch::add_pattern(&root, &name, &description.join(" "), "user", walked)?;
                        println!(
                            "Recorded pattern '{}' [{}].",
                            pat.name,
                            if pat.walked { "WALKED" } else { "UNVERIFIED" }
                        );
                    }
                },
                CiCommand::Lessons => println!("{}", ci_arch::format_lessons(&root, &cfg)?),
            }
        }
        IdeCommand::Discover => {
            let servers = setup::discover_local_servers().await;
            println!("{}", setup::format_discovered_servers(&servers));
        }
        IdeCommand::Escalate { prompt } => {
            let mut cfg = settings::load_runtime(&root)?;
            settings::apply_runtime_env(&mut cfg);
            let answer = run_senior_dev_escalation(&root, &cfg, &prompt.join(" ")).await?;
            println!("{}", answer);
        }
        IdeCommand::Setup {
            global,
            non_interactive,
            defaults,
            skip_probe,
        } => {
            let opts = SetupOptions {
                global,
                non_interactive,
                defaults,
                skip_probe,
                probe_endpoints: None,
            };
            let stdin = io::stdin();
            let mut stdout = io::stdout();
            setup::run_setup_io(&root, &opts, &mut stdin.lock(), &mut stdout).await?;
        }
    }

    Ok(true)
}
