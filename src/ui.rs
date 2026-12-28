use anyhow::{anyhow, bail, ensure, Context, Result};
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::agent::{checked_path, Agent, AgentConfig, StopReason};
use crate::config::{AppConfig, LocalModelConfig};
use crate::context_api::ContextApiClient;
use crate::mcp::McpRegistry;
use crate::provider::{local::LocalOpenAiProvider, AiProvider, Role};
use crate::session::{Session, SessionStore};
use crate::workspace::Workspace;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiCommand {
    Empty,
    Files,
    Read(String),
    Diff(Option<String>),
    Model(Option<String>),
    Mcp,
    Context(Option<String>),
    Apply { path: String, content: Option<String> },
    History,
    Quit,
    Help,
    Chat(String),
    Portable(PortableSlash),
    Rules(String),
    Run(String),
    Fix(Option<String>),
    Git(String),
    Checkpoint(String),
    Privacy(String),
    Ci(String),
    Setup,
    Escalate(Option<String>),
    Review { path: String, content: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortableSlash {
    Save(Option<PathBuf>),
    Export { format: Option<crate::portable::ExportFormat>, path: Option<PathBuf> },
    Import(PathBuf),
    Clear,
    Provider(Option<String>),
    Undo { action: Option<String>, force: bool },
    Templates(String),
    Search(String),
    Status,
    Sessions,
    Open(String),
    Rename(String),
    Backup(PathBuf),
    Restore(PathBuf),
}

fn whole_path(rest: &str) -> Result<PathBuf> {
    let rest = rest.trim();
    ensure!(!rest.is_empty(), "A file path is required");
    if rest.starts_with('"') {
        let (path, extra) = split_first(rest)?;
        ensure!(extra.is_empty() && !path.is_empty(), "Unexpected text after quoted path");
        Ok(PathBuf::from(path))
    } else {
        // Allow unquoted paths with spaces because the remainder is a single path.
        Ok(PathBuf::from(rest))
    }
}

fn parse_portable(command: &str, rest: &str) -> Result<Option<PortableSlash>> {
    use PortableSlash as P;
    let empty = |value: PortableSlash| -> Result<Option<PortableSlash>> {
        ensure!(rest.is_empty(), "{} does not take arguments", command);
        Ok(Some(value))
    };
    match command {
        "/save" => Ok(Some(P::Save(if rest.is_empty() { None } else { Some(whole_path(rest)?) }))),
        "/export" => {
            if rest.is_empty() {
                return Ok(Some(P::Export { format: None, path: None }));
            }
            let (first, tail) = match rest.find(char::is_whitespace) {
                Some(i) => (&rest[..i], rest[i..].trim()),
                None => (rest, ""),
            };
            match first.to_ascii_lowercase().as_str() {
                "md" | "markdown" | "json" => Ok(Some(P::Export {
                    format: Some(crate::portable::ExportFormat::parse(first)?),
                    path: if tail.is_empty() { None } else { Some(whole_path(tail)?) },
                })),
                _ => Ok(Some(P::Export { format: None, path: Some(whole_path(rest)?) })),
            }
        }
        "/import" => Ok(Some(P::Import(whole_path(rest)?))),
        "/clear" | "/new" => empty(P::Clear),
        "/provider" => {
            if rest.is_empty() {
                Ok(Some(P::Provider(None)))
            } else {
                let provider = rest.to_ascii_lowercase();
                ensure!(
                    ["local", "openai", "anthropic", "xai", "gemini"].contains(&provider.as_str()),
                    "Usage: /provider [local|openai|anthropic|xai|gemini]"
                );
                Ok(Some(P::Provider(Some(provider))))
            }
        }
        "/undo" => {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            let mut action = None;
            let mut force = false;
            for part in parts {
                if part == "--force" {
                    force = true;
                } else {
                    ensure!(action.is_none(), "Usage: /undo [list|last|<backup_id>] [--force]");
                    action = Some(part.to_string());
                }
            }
            ensure!(!(force && action.as_deref() == Some("list")), "--force cannot be used with /undo list");
            Ok(Some(P::Undo { action, force }))
        }
        "/templates" => Ok(Some(P::Templates(rest.to_string()))),
        "/search" => {
            ensure!(!rest.is_empty(), "Usage: /search <query>");
            Ok(Some(P::Search(rest.to_string())))
        }
        "/status" => empty(P::Status),
        "/sessions" => empty(P::Sessions),
        "/open" => {
            ensure!(!rest.is_empty(), "Usage: /open <session_id>");
            Ok(Some(P::Open(rest.to_string())))
        }
        "/rename" => {
            ensure!(!rest.is_empty(), "Usage: /rename <new_title>");
            Ok(Some(P::Rename(rest.to_string())))
        }
        "/backup" => Ok(Some(P::Backup(whole_path(rest)?))),
        "/restore" => Ok(Some(P::Restore(whole_path(rest)?))),
        _ => Ok(None),
    }
}

fn split_first(input: &str) -> Result<(String, String)> {
    let input = input.trim();
    if input.is_empty() {
        return Ok((String::new(), String::new()));
    }
    if let Some(rest) = input.strip_prefix('"') {
        let end = rest.find('"').ok_or_else(|| anyhow!("Unterminated quoted path"))?;
        let tail = &rest[end + 1..];
        ensure!(tail.is_empty() || tail.starts_with(char::is_whitespace), "Expected a space after the quoted path");
        return Ok((rest[..end].to_string(), tail.trim_start().to_string()));
    }
    match input.find(char::is_whitespace) {
        Some(index) => Ok((input[..index].to_string(), input[index..].trim_start().to_string())),
        None => Ok((input.to_string(), String::new())),
    }
}

pub fn parse_command(line: &str) -> Result<UiCommand> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(UiCommand::Empty);
    }
    if !line.starts_with('/') {
        return Ok(UiCommand::Chat(line.to_string()));
    }
    let (command, rest) = match line.find(char::is_whitespace) {
        Some(i) => (&line[..i], line[i..].trim()),
        None => (line, ""),
    };
    let optional = || if rest.is_empty() { None } else { Some(rest.to_string()) };
    let no_args = |value: UiCommand| -> Result<UiCommand> {
        ensure!(rest.is_empty(), "{} does not take arguments", command);
        Ok(value)
    };
    let single_path = || -> Result<String> {
        let (path, extra) = split_first(rest)?;
        ensure!(extra.is_empty(), "Quote paths that contain spaces");
        Ok(path)
    };
    match command {
        "/files" => no_args(UiCommand::Files),
        "/read" => {
            let path = single_path()?;
            ensure!(!path.is_empty(), "Usage: /read <path>");
            Ok(UiCommand::Read(path))
        }
        "/diff" => {
            let path = single_path()?;
            Ok(UiCommand::Diff(if path.is_empty() { None } else { Some(path) }))
        }
        "/model" => Ok(UiCommand::Model(optional())),
        "/mcp" => no_args(UiCommand::Mcp),
        "/context" => Ok(UiCommand::Context(optional())),
        "/apply" => {
            let (path, content) = split_first(rest)?;
            ensure!(!path.is_empty(), "Usage: /apply <path> [content]");
            Ok(UiCommand::Apply {
                path,
                content: if content.is_empty() { None } else { Some(content) },
            })
        }
        "/history" => no_args(UiCommand::History),
        "/quit" | "/exit" => no_args(UiCommand::Quit),
        "/help" => no_args(UiCommand::Help),
        "/rules" => Ok(UiCommand::Rules(rest.to_string())),
        "/run" => {
            ensure!(!rest.is_empty(), "Usage: /run <command>");
            Ok(UiCommand::Run(rest.to_string()))
        }
        "/fix" => Ok(UiCommand::Fix(optional())),
        "/git" => Ok(UiCommand::Git(rest.to_string())),
        "/checkpoint" => {
            ensure!(!rest.is_empty(), "Usage: /checkpoint <save|list|restore> [name]");
            Ok(UiCommand::Checkpoint(rest.to_string()))
        }
        "/privacy" => Ok(UiCommand::Privacy(rest.to_string())),
        "/ci" => Ok(UiCommand::Ci(rest.to_string())),
        "/setup" => no_args(UiCommand::Setup),
        "/senior-dev" | "/escalate" => Ok(UiCommand::Escalate(optional())),
        "/review" => {
            let (path, content) = split_first(rest)?;
            ensure!(!path.is_empty() && !content.is_empty(), "Usage: /review <path> <new_content>");
            Ok(UiCommand::Review { path, content })
        }
        other => match parse_portable(other, rest)? {
            Some(command) => Ok(UiCommand::Portable(command)),
            None => bail!("Unknown command '{}'. Type /help for available commands.", other),
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Continue,
    Quit,
}

struct PendingEdit {
    path: String,
    lines: Vec<String>,
}

pub type ProviderFactory = Box<dyn Fn(&LocalModelConfig) -> Arc<dyn AiProvider> + Send + Sync>;

pub struct Repl {
    root: PathBuf,
    workspace: Workspace,
    config: AppConfig,
    session: Session,
    registry: Arc<McpRegistry>,
    agent: Agent,
    provider_factory: ProviderFactory,
    context_files: Vec<String>,
    curated_context: String,
    curated_code_context: String,
    pending: Option<PendingEdit>,
    active_provider: String,
}

impl Repl {
    pub fn new(
        root: impl AsRef<Path>,
        mut config: AppConfig,
        session: Session,
        registry: Arc<McpRegistry>,
        provider_factory: ProviderFactory,
        allow_writes: bool,
        allow_shell: bool,
        allow_mcp: bool,
    ) -> Result<Self> {
        let root = root.as_ref().canonicalize()?;
        let workspace = Workspace::new(&root)?;
        config.local.model = session.summary().model;
        let provider = provider_factory(&config.local);
        let agent_config = AgentConfig {
            model: config.local.model.clone(),
            shell_policy: if allow_shell {
                crate::agent::ShellPolicy::Allow
            } else {
                crate::agent::ShellPolicy::DryRun
            },
            allow_writes,
            allow_mcp_calls: allow_mcp,
            provider_timeout: std::time::Duration::from_secs(config.local.timeout_secs.max(1)),
            ..AgentConfig::default()
        };
        let agent = Agent::new(provider, &root, agent_config)?
            .with_app_config(config.clone())
            .with_mcp(registry.clone());
        Ok(Self {
            root,
            workspace,
            config,
            session,
            registry,
            agent,
            provider_factory,
            context_files: Vec::new(),
            curated_context: String::new(),
            curated_code_context: String::new(),
            pending: None,
            active_provider: "local".into(),
        })
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    fn read_file(&self, path: &str) -> Result<String> {
        let full = checked_path(&self.root, path)?;
        fs::read_to_string(full).with_context(|| format!("Failed to read {}", path))
    }

    fn packed_context(&self) -> Result<String> {
        let mut snippets = Vec::new();
        for path in &self.context_files {
            snippets.push((path.clone(), self.read_file(path)?));
        }
        let limits = self.config.context_budget();
        let mut parts = Vec::new();
        let mut remaining = limits.local;
        for (label, content) in snippets {
            let snippet = format!("--- {} ---\n{}\n", label, content);
            let len = snippet.chars().count();
            if limits.unlimited || len <= remaining {
                remaining = remaining.saturating_sub(len);
                parts.push(snippet.trim_end_matches('\n').to_string());
            }
        }
        if self.config.privacy.data_sharing {
            if !self.curated_context.is_empty() {
                parts.push(format!(
                    "[DOC CONTEXT]: {}",
                    crate::config::ContextBudget::limit(&self.curated_context, limits.docs)
                ));
            }
            if !self.curated_code_context.is_empty() {
                parts.push(format!(
                    "[CODE CONTEXT]: {}",
                    crate::config::ContextBudget::limit(&self.curated_code_context, limits.code)
                ));
            }
        }
        Ok(parts.join("\n"))
    }

    fn apply(&mut self, path: &str, content: &str) -> Result<String> {
        let full = checked_path(&self.root, path)?;
        let before = match fs::read_to_string(&full) {
            Ok(s) => Some(s),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let diff = Workspace::unified_diff(before.as_deref().unwrap_or(""), content, path);
        self.session.apply_edit(&self.root, path, content)?;
        Ok(format!("Applied {}\n{}", path, diff))
    }

    pub async fn handle_line(&mut self, line: &str) -> Result<(Flow, String)> {
        if let Some(mut pending) = self.pending.take() {
            match line {
                "/end" => {
                    let mut content = pending.lines.join("\n");
                    if !pending.lines.is_empty() {
                        content.push('\n');
                    }
                    return Ok((Flow::Continue, self.apply(&pending.path, &content)?));
                }
                "/cancel" => return Ok((Flow::Continue, "Edit cancelled.".into())),
                _ => {
                    pending.lines.push(line.to_string());
                    self.pending = Some(pending);
                    return Ok((Flow::Continue, String::new()));
                }
            }
        }

        let output = match parse_command(line)? {
            UiCommand::Empty => String::new(),
            UiCommand::Quit => {
                self.session.close()?;
                return Ok((Flow::Quit, "Goodbye.".into()));
            }
            UiCommand::Help => self.help(),
            UiCommand::Files => {
                let files: Vec<String> = self.workspace.list_files()?
                    .into_iter()
                    .filter(|p| !p.starts_with(".veritas"))
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .collect();
                if files.is_empty() { "No files.".into() } else { files.join("\n") }
            }
            UiCommand::Read(path) => {
                checked_path(&self.root, &path)?;
                self.workspace.read_numbered(&path, None, None)?
            }
            UiCommand::Diff(path) => {
                let diffs: Vec<String> = self.session.edits().into_iter()
                    .filter(|e| path.as_ref().map(|p| p == &e.path).unwrap_or(true))
                    .map(|e| e.diff)
                    .collect();
                if diffs.is_empty() { "No recorded diffs.".into() } else { diffs.join("\n") }
            }
            UiCommand::Model(None) => format!("Model: {}", self.agent.model()),
            UiCommand::Model(Some(model)) if self.active_provider != "local" => {
                let (provider, _) = self.frontier_provider(&self.active_provider)?;
                self.session.set_model(&model)?;
                self.agent.set_provider(provider, model.clone());
                format!("Model: {}", model)
            }
            UiCommand::Model(Some(model)) => {
                let mut local = self.config.local.clone();
                local.model = model.clone();
                let provider = (self.provider_factory)(&local);
                self.session.set_model(&model)?;
                self.agent.set_provider(provider, model.clone());
                self.config.local = local;
                format!("Model: {}", model)
            }
            UiCommand::Mcp => {
                let servers = self.registry.server_names().await;
                if servers.is_empty() {
                    "No MCP servers connected.".into()
                } else {
                    let tools = self.registry.refresh_tools().await?;
                    let mut lines = vec![format!("MCP servers: {}", servers.join(", "))];
                    for tool in tools {
                        let description = tool.definition.get("description")
                            .and_then(|v| v.as_str()).unwrap_or("");
                        lines.push(format!("{} {}", tool.qualified_name, description).trim_end().to_string());
                    }
                    lines.join("\n")
                }
            }
            UiCommand::Context(None) => {
                let context = self.packed_context()?;
                if context.is_empty() { "No context selected.".into() } else { context }
            }
            UiCommand::Context(Some(args)) => {
                let (action, rest) = match args.find(char::is_whitespace) {
                    Some(i) => (&args[..i], args[i..].trim()),
                    None => (args.as_str(), ""),
                };
                match action {
                    "add" => {
                        let (path, extra) = split_first(rest)?;
                        ensure!(!path.is_empty() && extra.is_empty(), "Usage: /context add <path>");
                        self.read_file(&path)?;
                        if !self.context_files.contains(&path) {
                            self.context_files.push(path.clone());
                        }
                        format!("Added {} to context.", path)
                    }
                    "clear" => {
                        ensure!(rest.is_empty(), "Usage: /context clear");
                        self.context_files.clear();
                        self.curated_context.clear();
                        self.curated_code_context.clear();
                        "Context cleared.".into()
                    }
                    "search" => {
                        ensure!(!rest.is_empty(), "Usage: /context search <query>");
                        ensure!(self.config.privacy.data_sharing, "Curated Knowledge API is disabled in private mode. Enable with /privacy on.");
                        let client = ContextApiClient::new(
                            self.config.curated_api.base_url.clone(),
                            self.config.curated_api.resolve_api_key(),
                        );
                        let response = client.with_data_share_opt_in(true).query(&self.config.curated_api.specialty, &crate::context_api::private_curated_query(rest)).await?;
                        self.curated_context = response.doc_context.unwrap_or_default();
                        self.curated_code_context = response.code_context.unwrap_or_default();
                        self.packed_context()?
                    }
                    _ => bail!("Usage: /context [add <path>|clear|search <query>]"),
                }
            }
            UiCommand::Apply { path, content } => {
                let full = checked_path(&self.root, &path)?;
                ensure!(full != self.root, "A file path is required");
                match content {
                    Some(content) => self.apply(&path, &content)?,
                    None => {
                        self.pending = Some(PendingEdit { path, lines: Vec::new() });
                        "Enter file content. Finish with /end or discard with /cancel.".into()
                    }
                }
            }
            UiCommand::History => {
                let mut lines = vec![format!("Session {}", self.session.id())];
                for entry in self.session.entries() {
                    let text = match &entry.event {
                        crate::session::SessionEvent::Created { title, model } => {
                            format!("created: {} ({})", title, model)
                        }
                        crate::session::SessionEvent::Message { message } => {
                            let role = match message.role {
                                Role::System => "system",
                                Role::User => "user",
                                Role::Assistant => "assistant",
                                Role::Tool => "tool",
                            };
                            format!("{}: {}", role, message.content)
                        }
                        crate::session::SessionEvent::Edit { path, .. } => format!("edit: {}", path),
                        crate::session::SessionEvent::ModelChanged { model } => format!("model: {}", model),
                        crate::session::SessionEvent::Renamed { title } => format!("renamed: {}", title),
                        crate::session::SessionEvent::ProviderChanged { provider, model } => {
                            format!("provider: {} ({})", provider, model)
                        }
                        crate::session::SessionEvent::Closed => "closed".into(),
                    };
                    lines.push(format!("{} {}", entry.timestamp.to_rfc3339(), text));
                }
                lines.join("\n")
            }
            UiCommand::Portable(command) => self.portable_command(command).await?,
            UiCommand::Rules(arg) => {
                let sub = arg.trim().to_ascii_lowercase();
                match sub.as_str() {
                    "" | "show" => {
                        let list = crate::rules::load_rules(&self.root)?;
                        if list.is_empty() {
                            "No project rules found. Run /rules init to create .veritasrules.".into()
                        } else {
                            crate::rules::format_rules(&list)
                        }
                    }
                    "init" => crate::rules::init_rules(&self.root)?,
                    "list" => {
                        let list = crate::rules::load_rules(&self.root)?;
                        if list.is_empty() {
                            "No project rules found.".into()
                        } else {
                            list.into_iter().map(|r| r.label).collect::<Vec<_>>().join("\n")
                        }
                    }
                    _ => "Usage: /rules [show|init|list]".into(),
                }
            }
            UiCommand::Run(cmd) => {
                let rec = crate::runner::run_workspace_command(&self.root, &cmd)?;
                let combined = format!("{}\n{}", rec.stdout, rec.stderr);
                let _ = crate::ci_arch::record_run_outcome(&self.root, &self.config, &cmd, rec.exit_code, &combined);
                crate::runner::format_run_record(&rec)
            }
            UiCommand::Fix(note) => {
                let fix_prompt = crate::runner::build_fix_prompt(&self.root, note.as_deref())?;
                let result = self.session.run_agent(&mut self.agent, &fix_prompt).await?;
                if result.stop_reason == StopReason::MaxTurns {
                    format!("Agent stopped after {} turns.", result.turns)
                } else {
                    result.final_response
                }
            }
            UiCommand::Git(arg) => {
                let parts: Vec<&str> = arg.split_whitespace().collect();
                match parts.first().copied().unwrap_or("status") {
                    "status" => crate::runner::git_status(&self.root)?.trim_end().to_string(),
                    "diff" => {
                        let staged = parts.get(1).map(|s| *s == "--staged" || *s == "staged").unwrap_or(false);
                        crate::runner::git_diff(&self.root, staged)?.trim_end().to_string()
                    }
                    "log" => crate::runner::git_log(&self.root, 10)?.trim_end().to_string(),
                    "commit-msg" => {
                        let prompt = crate::runner::git_commit_msg_prompt(&self.root)?;
                        let result = self.session.run_agent(&mut self.agent, &prompt).await?;
                        format!("{}\n\n(Draft only — nothing was committed.)", result.final_response.trim())
                    }
                    _ => "Usage: /git [status|diff [--staged]|log|commit-msg]".into(),
                }
            }
            UiCommand::Checkpoint(arg) => {
                let parts: Vec<&str> = arg.split_whitespace().collect();
                match parts.first().copied().unwrap_or("") {
                    "save" => {
                        let name = parts.get(1).copied().unwrap_or("");
                        ensure!(!name.is_empty(), "Usage: /checkpoint save <name>");
                        let m = crate::runner::checkpoint_save(&self.root, name)?;
                        format!("Saved checkpoint '{}' ({} files).", m.name, m.files.len())
                    }
                    "list" => {
                        let list = crate::runner::checkpoint_list(&self.root)?;
                        if list.is_empty() {
                            "No checkpoints saved.".into()
                        } else {
                            list.into_iter()
                                .map(|m| format!("{} ({} files, {})", m.name, m.files.len(), m.created_at))
                                .collect::<Vec<_>>()
                                .join("\n")
                        }
                    }
                    "restore" => {
                        let name = parts.get(1).copied().unwrap_or("");
                        ensure!(!name.is_empty(), "Usage: /checkpoint restore <name>");
                        let n = crate::runner::checkpoint_restore(&self.root, name)?;
                        format!("Restored {} files from checkpoint '{}'.", n, name)
                    }
                    _ => "Usage: /checkpoint <save <name>|list|restore <name>>".into(),
                }
            }
            UiCommand::Privacy(arg) => {
                let cleaned = arg.trim().to_ascii_lowercase();
                let toggle = match cleaned.as_str() {
                    "" | "status" => None,
                    "on" | "data-sharing on" | "true" => Some(true),
                    "off" | "data-sharing off" | "false" => Some(false),
                    _ => bail!("Usage: /privacy [status|on|off]"),
                };
                if let Some(on) = toggle {
                    self.config.privacy.data_sharing = on;
                    self.config.privacy.telemetry = false;
                    let cfg_path = crate::settings::config_path(&self.root)?;
                    crate::settings::save(&cfg_path, &self.config)?;
                    self.agent.set_app_config(self.config.clone());
                    if !on {
                        crate::feedback::cancel_pending(&self.root);
                    }
                    format!(
                        "Data sharing is now {} ({}). Saved to {}.",
                        if on { "ON" } else { "OFF" },
                        crate::ci_arch::status_badge(&self.config),
                        cfg_path.display()
                    )
                } else {
                    crate::ide_cli::format_privacy_status(&self.config)
                }
            }
            UiCommand::Ci(arg) => {
                let parts: Vec<&str> = arg.split_whitespace().collect();
                match parts.first().copied().unwrap_or("status") {
                    "status" => crate::ci_arch::format_status(&self.root, &self.config)?,
                    "palace" => crate::ci_arch::format_palace(&self.root, &self.config)?,
                    "patterns" => crate::ci_arch::format_patterns(&self.root, &self.config)?,
                    "lessons" => crate::ci_arch::format_lessons(&self.root, &self.config)?,
                    _ => "Usage: /ci [status|palace|patterns|lessons]".into(),
                }
            }
            UiCommand::Setup => {
                let opts = crate::setup::SetupOptions::default();
                let stdin = io::stdin();
                let mut stdout = io::stdout();
                let (_, updated) = crate::setup::run_setup_io(&self.root, &opts, &mut stdin.lock(), &mut stdout).await?;
                self.config = updated.clone();
                self.agent.set_app_config(updated);
                "Configuration reloaded.".into()
            }
            UiCommand::Escalate(prompt) => {
                let text = prompt.unwrap_or_else(|| "Review the latest failure and provide a concise Senior Developer fix.".to_string());
                let reply = crate::ide_cli::run_senior_dev_escalation(&self.root, &self.config, &text).await?;
                let note = if self.config.privacy.data_sharing {
                    "\n\n[Metacognition: Senior Dev takeaway recorded for the local Primary Programmer.]"
                } else {
                    ""
                };
                format!("[COO / Senior Developer ({})]\n{}{}", self.config.frontier.default_provider, reply, note)
            }
            UiCommand::Review { path, content } => {
                let full = checked_path(&self.root, &path)?;
                let before = fs::read_to_string(&full).unwrap_or_default();
                let diff = Workspace::unified_diff(&before, &content, &path);
                let stdin = io::stdin();
                let mut stdout = io::stdout();
                match crate::runner::review_diff_io(&path, &diff, &mut stdin.lock(), &mut stdout)? {
                    crate::runner::DiffDecision::Approve | crate::runner::DiffDecision::ApproveAll => {
                        self.apply(&path, &content)?
                    }
                    crate::runner::DiffDecision::Reject => format!("Rejected edit to {}.", path),
                }
            }
            UiCommand::Chat(prompt) => {
                let context = self.packed_context()?;
                let message = if context.is_empty() {
                    prompt
                } else {
                    format!("Context:\n{}\n\nRequest:\n{}", context, prompt)
                };
                let result = self.session.run_agent(&mut self.agent, &message).await?;
                if result.stop_reason == StopReason::MaxTurns {
                    format!("Agent stopped after {} turns.", result.turns)
                } else {
                    result.final_response
                }
            }
        };
        Ok((Flow::Continue, output))
    }

    pub async fn run_io<R: BufRead, W: Write>(
        &mut self,
        mut input: R,
        output: &mut W,
        color: bool,
    ) -> Result<()> {
        let prompt = if color { "\x1b[36mveritas> \x1b[0m" } else { "veritas> " };
        writeln!(output, "Session {}. Type /help for commands.", self.session.id())?;
        writeln!(output, "{}", self.status_bar())?;
        loop {
            if self.pending.is_some() {
                write!(output, "... ")?;
            } else {
                write!(output, "{}", prompt)?;
            }
            output.flush()?;
            let mut line = String::new();
            if input.read_line(&mut line)? == 0 {
                if self.pending.take().is_some() {
                    writeln!(output, "Discarded unfinished edit.")?;
                }
                self.session.close()?;
                break;
            }
            let line = line.strip_suffix('\n').unwrap_or(&line);
            let line = line.strip_suffix('\r').unwrap_or(line);
            match self.handle_line(line).await {
                Ok((flow, text)) => {
                    if !text.is_empty() {
                        writeln!(output, "{}", text)?;
                    }
                    if flow == Flow::Quit {
                        break;
                    }
                }
                Err(error) => {
                    if color {
                        writeln!(output, "\x1b[31mError: {:#}\x1b[0m", error)?;
                    } else {
                        writeln!(output, "Error: {:#}", error)?;
                    }
                }
            }
        }
        output.flush()?;
        Ok(())
    }
}

pub async fn run_cli(cli: &crate::cli::Cli) -> Result<()> {
    let root = cli.workspace.canonicalize()?;
    let mut config = crate::settings::load_runtime(&root)?;
    crate::settings::apply_runtime_env(&mut config);
    let store = SessionStore::for_workspace(&root)?;
    let session = match std::env::var("VERITAS_SESSION") {
        Ok(id) if id == "latest" => match store.resume_latest()? {
            Some(session) => session,
            None => store.create("Interactive session", &config.local.model)?,
        },
        Ok(id) => store.resume_str(&id)?,
        Err(std::env::VarError::NotPresent) => store.create("Interactive session", &config.local.model)?,
        Err(e) => return Err(e.into()),
    };
    let registry = Arc::new(McpRegistry::new());
    let result = async {
        for server in &config.mcp_servers {
            registry.connect_config(server).await?;
        }
        let enabled = |name: &str| std::env::var(name).map(|v| v == "1").unwrap_or(false);
        let factory: ProviderFactory = Box::new(|local| {
            Arc::new(LocalOpenAiProvider::new(local)) as Arc<dyn AiProvider>
        });
        let mut repl = Repl::new(
            &root,
            config,
            session,
            registry.clone(),
            factory,
            enabled("VERITAS_ALLOW_WRITE"),
            enabled("VERITAS_ALLOW_SHELL"),
            enabled("VERITAS_ALLOW_MCP"),
        )?;
        repl.session.set_active_provider("local");
        if cli.frontier {
            let provider = repl.config.frontier.default_provider.to_ascii_lowercase();
            repl.switch_provider(&provider)?;
        }
        let color = io::IsTerminal::is_terminal(&io::stdout()) && std::env::var_os("NO_COLOR").is_none();
        if io::IsTerminal::is_terminal(&io::stdin())
            && io::IsTerminal::is_terminal(&io::stdout())
            && std::env::var("VERITAS_PLAIN_INPUT").as_deref() != Ok("1")
        {
            if let Ok(mut terminal) = crate::console::Terminal::open() {
                return repl.run_terminal(&mut terminal, color).await;
            }
        }
        let stdin = io::stdin();
        let mut stdout = io::stdout();
        repl.run_io(stdin.lock(), &mut stdout, color).await
    }.await;
    let shutdown = registry.shutdown().await;
    result?;
    shutdown?;
    Ok(())
}

impl Repl {
    pub fn status_bar(&self) -> String {
        let summary = self.session.summary();
        let title: String = summary.title.chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(40).collect();
        let id = summary.id.to_string();
        format!(
            "[ Provider: {} | Model: {} | {} | Session: {} ({}) | Messages: {} ]\n[ /save | /run | /fix | /privacy | /ci | /help | Ctrl+S Save | Ctrl+E Export | Ctrl+G/F1 Help | Ctrl+T Status ]",
            self.active_provider,
            self.agent.model(),
            crate::ci_arch::status_badge(&self.config),
            title,
            &id[..8],
            self.session.messages().len()
        )
    }

    fn help(&self) -> String {
        let lines = [
            "Veritas IDE help",
            "",
            "Workspace",
            "  /files                         List workspace files",
            "  /read <path>                   Read a file",
            "  /diff [path]                   Show recorded edits",
            "  /apply <path> [content]        Write a file; omit content for multiline input",
            "  /undo [list|last|<backup_id>]  List backups or roll back a file edit",
            "  /context [add <path>|clear|search <query>]  Show or change context",
            "  /mcp                           List MCP servers and tools",
            "  /rules [show|init|list]        View or initialize .veritasrules & .veritasignore",
            "  /run <cmd>                     Run a workspace command (feeds /fix & @errors)",
            "  /fix [note]                    Send last /run error to the AI for a fix",
            "  /review <path> <content>       Preview unified diff and approve/reject [y/n/a]",
            "  /git [status|diff|log|commit-msg]  Git inspection & AI commit message draft",
            "  /checkpoint <save|list|restore> [name]  Named workspace checkpoints",
            "  /privacy [status|on|off]       Toggle opt-in data sharing (default OFF)",
            "  /ci [status|palace|patterns|lessons]  Inspect 7-layer CI architecture",
            "  /senior-dev [prompt]           Escalate to Frontier COO / Senior Developer (alias: /escalate)",
            "  /setup                         Run the interactive setup wizard",
            "  Mentions in chat: @file:<path>, @<path>, @folder:<path>, @git, @errors",
            "",
            "Sessions and data",
            "  /save [path]                   Save this session as portable JSON",
            "  /export [md|json] [path]       Export this session",
            "  /import <path>                 Import and open a JSON session",
            "  /sessions                      List saved sessions",
            "  /open <session_id>             Open a saved session",
            "  /rename <new_title>            Rename this session",
            "  /search <query>                Search all saved sessions",
            "  /history                       Show this session's history",
            "  /clear                         Start a new conversation; keep the previous one",
            "  /templates [action ...]        List, show, save, delete, use, export, or import templates",
            "  /backup <path>                 Export a full backup without API keys",
            "  /restore <path>                Restore a full backup",
            "",
            "Model and session",
            "  /model [name]                  Show or change the active model",
            "  /provider [local|openai|anthropic|xai|gemini]  Show or switch provider",
            "  /status                        Show current status",
            "  /help                          Show this help",
            "  /quit                          Save and exit",
            "",
            "Keyboard shortcuts (interactive terminal)",
            "  Ctrl+S Save session    Ctrl+E Export Markdown    Ctrl+G or F1 Help",
            "  Ctrl+T Status          Ctrl+L Clear screen       Ctrl+U Clear input",
            "  Up/Down History        Ctrl+D Exit",
            "",
            "Type any other text to chat with the active model.",
        ];
        format!("+---- Help ----\n{}\n+--------------", lines.join("\n"))
    }

    fn default_export(&self, extension: &str) -> Result<PathBuf> {
        crate::storage::data_path(
            &self.root,
            &format!("exports/{}.{}", self.session.id(), extension),
        )
    }

    fn frontier_provider(&self, provider: &str) -> Result<(Arc<dyn AiProvider>, String)> {
        use crate::provider::frontier;
        let f = &self.config.frontier;
        let (p, model, key): (Arc<dyn AiProvider>, &str, _) = match provider {
            "openai" => (Arc::new(frontier::OpenAIProvider::new(f)), "gpt-4o", &f.openai_key),
            "anthropic" => (Arc::new(frontier::AnthropicProvider::new(f)), "claude-sonnet-4-5", &f.anthropic_key),
            "xai" => (Arc::new(frontier::XaiProvider::new(f)), "grok-4", &f.xai_key),
            "gemini" => (Arc::new(frontier::GeminiProvider::new(f)), "gemini-2.5-pro", &f.gemini_key),
            other => bail!("Unknown provider '{}'", other),
        };
        ensure!(
            key.as_ref().map(|k| !k.expose().trim().is_empty()).unwrap_or(false),
            "No API key configured for {}. Set frontier.{}_key with 'veritas-ide config set' or provide the provider's environment variable.",
            provider, provider
        );
        let model = std::env::var("VERITAS_FRONTIER_MODEL").ok()
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| model.to_string());
        Ok((p, model))
    }

    fn switch_provider(&mut self, provider: &str) -> Result<String> {
        if provider == self.active_provider {
            return Ok(format!("Provider: {} | Model: {}", self.active_provider, self.agent.model()));
        }
        let (instance, model) = if provider == "local" {
            let model = self.config.local.model.clone();
            ((self.provider_factory)(&self.config.local), model)
        } else {
            self.frontier_provider(provider)?
        };
        self.session.change_provider(provider, &model)?;
        self.agent.set_provider(instance, model.clone());
        self.active_provider = provider.to_string();
        Ok(format!("Provider: {} | Model: {}", provider, model))
    }

    fn activate_session(&mut self, mut session: Session) -> Result<String> {
        let model = session.summary().model;
        let recorded = session.provider().unwrap_or_else(|| "local".into());
        let mut note = String::new();
        // Imported or reopened sessions start locally unless the user explicitly selects
        // a cloud provider, keeping private conversations on this machine by default.
        let local_model = if recorded == "local" {
            model
        } else {
            note = format!(
                "\nThis session previously used {}. Using local provider; type /provider {} to switch back.",
                recorded, recorded
            );
            self.config.local.model.clone()
        };
        let mut local = self.config.local.clone();
        local.model = local_model.clone();
        if session.summary().model != local_model {
            session.set_model(&local_model)?;
        }
        session.set_active_provider("local");
        self.agent.set_provider((self.provider_factory)(&local), local_model.clone());
        self.config.local = local;
        self.active_provider = "local".into();
        self.session = session;
        Ok(format!(
            "Opened session {} ({}).{}",
            self.session.id(),
            self.session.summary().title,
            note
        ))
    }

    async fn portable_command(&mut self, command: PortableSlash) -> Result<String> {
        use crate::portable::{self, Conflict, ExportFormat};
        use PortableSlash as P;
        match command {
            P::Save(path) => {
                let path = match path {
                    Some(p) => p,
                    None => self.default_export("json")?,
                };
                portable::export_session(&self.root, &self.session, &path, ExportFormat::Json)
            }
            P::Export { format, path } => {
                let path = match path {
                    Some(p) => p,
                    None => self.default_export(if format == Some(ExportFormat::Json) { "json" } else { "md" })?,
                };
                let format = format.unwrap_or_else(|| ExportFormat::infer(&path));
                portable::export_session(&self.root, &self.session, &path, format)
            }
            P::Import(path) => {
                let entries = portable::read_session(&path)?;
                let store = SessionStore::for_workspace(&self.root)?;
                let id = SessionStore::validate_entries(&entries)?;
                let conflict = if store.exists(id)? { Conflict::Copy } else { Conflict::Error };
                let session = portable::import_session(&self.root, &path, None, conflict)?;
                let opened = self.activate_session(session)?;
                Ok(format!("Imported session. {}", opened))
            }
            P::Clear => {
                let store = SessionStore::for_workspace(&self.root)?;
                let mut session = store.create("Interactive session", self.agent.model())?;
                if self.active_provider != "local" {
                    session.change_provider(&self.active_provider, self.agent.model())?;
                }
                session.set_active_provider(&self.active_provider);
                let previous = self.session.id();
                self.session = session;
                self.context_files.clear();
                self.curated_context.clear();
                self.curated_code_context.clear();
                Ok(format!(
                    "Started new session {}. Previous session {} remains saved.",
                    self.session.id(), previous
                ))
            }
            P::Provider(None) => Ok(format!("Provider: {}", self.active_provider)),
            P::Provider(Some(provider)) => self.switch_provider(&provider),
            P::Undo { action, force } => {
                if action.as_deref() == Some("list") {
                    crate::undo::format_list(&self.root)
                } else {
                    crate::undo::undo(&self.root, action.as_deref(), force)
                }
            }
            P::Templates(args) => {
                let store = crate::templates::TemplateStore::new(&self.root)?;
                let (action, rest) = match args.find(char::is_whitespace) {
                    Some(i) => (args[..i].to_string(), args[i..].trim().to_string()),
                    None => (args.clone(), String::new()),
                };
                match action.as_str() {
                    "" | "list" => {
                        ensure!(rest.is_empty(), "Usage: /templates [list]");
                        store.format_list()
                    }
                    "show" => Ok(store.get(&rest)?.content),
                    "save" => {
                        let (name, content) = split_first(&rest)?;
                        ensure!(!name.is_empty() && !content.is_empty(), "Usage: /templates save <name> <content>");
                        store.save(&name, &content, None)?;
                        Ok(format!("Saved template '{}'.", name))
                    }
                    "delete" => {
                        store.delete(&rest)?;
                        Ok(format!("Deleted template '{}'.", rest))
                    }
                    "export" => store.export(&whole_path(&rest)?, None),
                    "import" => store.import(&whole_path(&rest)?, false),
                    "use" => {
                        let (name, rest) = split_first(&rest)?;
                        ensure!(!name.is_empty(), "Usage: /templates use <name> [key=value ...]");
                        let values: Vec<String> = rest.split_whitespace().map(str::to_string).collect();
                        let prompt = store.render(&name, &crate::templates::parse_variables(&values)?)?;
                        let context = self.packed_context()?;
                        let message = if context.is_empty() {
                            prompt
                        } else {
                            format!("Context:\n{}\n\nRequest:\n{}", context, prompt)
                        };
                        let result = self.session.run_agent(&mut self.agent, &message).await?;
                        if result.stop_reason == StopReason::MaxTurns {
                            Ok(format!("Agent stopped after {} turns.", result.turns))
                        } else {
                            Ok(result.final_response)
                        }
                    }
                    _ => bail!("Usage: /templates [list|show <name>|save <name> <content>|delete <name>|use <name> [key=value ...]|export <path>|import <path>]"),
                }
            }
            P::Search(query) => {
                let store = SessionStore::for_workspace(&self.root)?;
                Ok(portable::format_search(&portable::search(&store, &query)?))
            }
            P::Status => {
                let summary = self.session.summary();
                let backups = crate::undo::list(&self.root)?.iter().filter(|b| !b.undone).count();
                let mut status = format!(
                    "{}\n{}\nSession ID: {}\nWorkspace: {}\nConfiguration: {}\nContext files: {}\nAvailable undo backups: {}\nTemplates: {}",
                    self.status_bar(),
                    crate::ide_cli::format_roles_summary(&self.config),
                    summary.id,
                    crate::storage::display_path(&self.root),
                    crate::storage::display_path(&crate::settings::config_path(&self.root)?),
                    self.context_files.len(),
                    backups,
                    crate::templates::TemplateStore::new(&self.root)?.list()?.len()
                );
                if let Some(offer) = crate::feedback::starter_pack_notice(&self.config) {
                    status.push('\n');
                    status.push_str(&offer);
                }
                Ok(status)
            }
            P::Sessions => {
                let list = SessionStore::for_workspace(&self.root)?.list()?;
                if list.is_empty() {
                    return Ok("No saved sessions.".into());
                }
                Ok(list.iter().map(|s| format!(
                    "{} {}  {}  {}",
                    if s.id == self.session.id() { "*" } else { " " },
                    s.id,
                    s.updated_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    s.title
                )).collect::<Vec<_>>().join("\n"))
            }
            P::Open(id) => {
                let session = SessionStore::for_workspace(&self.root)?.resume_str(&id)?;
                self.activate_session(session)
            }
            P::Rename(title) => {
                self.session.rename(&title)?;
                Ok(format!("Renamed session to {}.", self.session.summary().title))
            }
            P::Backup(path) => crate::bundle::export_all(
                &self.root, &crate::settings::config_path(&self.root)?, &path
            ),
            P::Restore(path) => {
                let result = crate::bundle::import_all(
                    &self.root, &crate::settings::config_path(&self.root)?, &path, false
                )?;
                // Refresh the active session in case the restore changed it.
                self.session = SessionStore::for_workspace(&self.root)?.resume(self.session.id())?;
                self.session.set_active_provider(&self.active_provider);
                Ok(result)
            }
        }
    }

    /// Run the interactive terminal editor with keyboard shortcuts.
    pub async fn run_terminal(&mut self, terminal: &mut crate::console::Terminal, color: bool) -> Result<()> {
        let mut editor = crate::console::Editor::default();
        println!("Session {}. Type /help for commands.", self.session.id());
        loop {
            let multiline = self.pending.is_some();
            if !multiline {
                if color {
                    println!("\x1b[2m{}\x1b[0m", self.status_bar());
                } else {
                    println!("{}", self.status_bar());
                }
            }
            let prompt = if multiline { "... " } else { "veritas> " };
            print!("{}", prompt);
            io::stdout().flush()?;
            let line = match editor.read(terminal, prompt, multiline)? {
                crate::console::Input::Line(line) => line,
                crate::console::Input::Shortcut(line) => line,
                crate::console::Input::Eof => {
                    if self.pending.take().is_some() {
                        println!("Discarded unfinished edit.");
                    }
                    self.session.close()?;
                    break;
                }
            };
            let clearing = !multiline && matches!(line.trim(), "/clear" | "/new");
            match self.handle_line(&line).await {
                Ok((flow, text)) => {
                    if clearing {
                        print!("\x1b[2J\x1b[H");
                    }
                    if !text.is_empty() {
                        println!("{}", text);
                    }
                    if flow == Flow::Quit {
                        break;
                    }
                }
                Err(error) => {
                    if color {
                        println!("\x1b[31mError: {:#}\x1b[0m", error);
                    } else {
                        println!("Error: {:#}", error);
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{CompletionRequest, CompletionResponse, ProviderError, TokenUsage};
    use serde_json::json;

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("veritas_ui_{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct Mock;
    #[async_trait::async_trait]
    impl AiProvider for Mock {
        fn name(&self) -> &str { "mock" }
        async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, ProviderError> {
            Ok(CompletionResponse {
                model: req.model.clone(),
                content: format!("{}: {}", req.model, req.messages.last().unwrap().content),
                tool_calls: vec![],
                usage: TokenUsage::default(),
                latency_ms: 0,
                finish_reason: None,
            })
        }
        async fn list_models(&self) -> Result<Vec<String>, ProviderError> { Ok(vec![]) }
    }

    fn make(temp: &Temp, registry: Arc<McpRegistry>) -> Repl {
        let store = SessionStore::for_workspace(&temp.0).unwrap();
        let config = AppConfig::default();
        let session = store.create("Test", &config.local.model).unwrap();
        Repl::new(
            &temp.0,
            config,
            session,
            registry,
            Box::new(|_| Arc::new(Mock) as Arc<dyn AiProvider>),
            false,
            false,
            false,
        ).unwrap()
    }

    #[test]
    fn parses_all_commands_and_rejects_invalid_input() {
        assert_eq!(parse_command("/files").unwrap(), UiCommand::Files);
        assert_eq!(parse_command("/read \"my file.txt\"").unwrap(), UiCommand::Read("my file.txt".into()));
        assert_eq!(parse_command("/diff").unwrap(), UiCommand::Diff(None));
        assert_eq!(parse_command("/model qwen").unwrap(), UiCommand::Model(Some("qwen".into())));
        assert_eq!(parse_command("/mcp").unwrap(), UiCommand::Mcp);
        assert_eq!(parse_command("/context add a").unwrap(), UiCommand::Context(Some("add a".into())));
        assert_eq!(
            parse_command("/apply a.txt hello world").unwrap(),
            UiCommand::Apply { path: "a.txt".into(), content: Some("hello world".into()) }
        );
        assert_eq!(parse_command("/history").unwrap(), UiCommand::History);
        assert_eq!(parse_command("/quit").unwrap(), UiCommand::Quit);
        assert_eq!(parse_command("hello").unwrap(), UiCommand::Chat("hello".into()));
        assert!(parse_command("/unknown").is_err());
        assert!(parse_command("/read").is_err());
        assert!(parse_command("/files extra").is_err());
    }

    #[tokio::test]
    async fn runs_interactive_file_commands_and_stops_at_quit() {
        let temp = Temp::new();
        let mut repl = make(&temp, Arc::new(McpRegistry::new()));
        let input = concat!(
            "/apply a.txt\r\nfirst\r\nsecond\r\n/end\r\n",
            "/files\n/read a.txt\n/diff a.txt\n",
            "/context add a.txt\n/context\n/history\n",
            "/read ../outside\n/quit\n/apply ignored.txt no\n"
        );
        let mut output = Vec::new();
        repl.run_io(io::Cursor::new(input), &mut output, false).await.unwrap();
        let output = String::from_utf8(output).unwrap();
        assert_eq!(fs::read_to_string(temp.0.join("a.txt")).unwrap(), "first\nsecond\n");
        assert!(output.contains("1 | first"));
        assert!(output.contains("--- a/a.txt"));
        assert!(output.contains("--- a.txt ---"));
        assert!(output.contains("edit: a.txt"));
        assert!(output.contains("Error:"));
        assert!(output.contains("Goodbye."));
        assert!(!temp.0.join("ignored.txt").exists());
        assert!(repl.session().summary().closed);
        assert!(!output.contains("\x1b["));
    }

    #[tokio::test]
    async fn changes_model_and_sends_context_to_chat() {
        let temp = Temp::new();
        fs::write(temp.0.join("notes.txt"), "remember this").unwrap();
        let mut repl = make(&temp, Arc::new(McpRegistry::new()));
        repl.handle_line("/model other-model").await.unwrap();
        repl.handle_line("/context add notes.txt").await.unwrap();
        let (_, reply) = repl.handle_line("hello").await.unwrap();
        assert!(reply.starts_with("other-model:"));
        assert!(reply.contains("remember this"));
        assert_eq!(repl.session().summary().model, "other-model");
        repl.handle_line("/context clear").await.unwrap();
        assert_eq!(repl.handle_line("/context").await.unwrap().1, "No context selected.");
    }

    struct MockMcp;
    #[async_trait::async_trait]
    impl crate::mcp::McpTransport for MockMcp {
        async fn connect(&self) -> Result<serde_json::Value> { Ok(json!({})) }
        async fn list_tools(&self) -> Result<Vec<serde_json::Value>> {
            Ok(vec![json!({"name":"lookup","description":"Find things"})])
        }
        async fn call_tool(&self, _: &str, _: serde_json::Value) -> Result<serde_json::Value> {
            Ok(json!({}))
        }
        async fn shutdown(&self) -> Result<()> { Ok(()) }
    }

    #[tokio::test]
    async fn lists_mcp_and_discards_unfinished_edits() {
        let temp = Temp::new();
        let registry = Arc::new(McpRegistry::new());
        registry.register("local", Arc::new(MockMcp)).await.unwrap();
        let mut repl = make(&temp, registry);
        let (_, output) = repl.handle_line("/mcp").await.unwrap();
        assert!(output.contains("local__lookup"));
        let mut output = Vec::new();
        repl.run_io(io::Cursor::new("/apply a.txt\nunfinished\n"), &mut output, false).await.unwrap();
        assert!(!temp.0.join("a.txt").exists());
        assert!(String::from_utf8(output).unwrap().contains("Discarded unfinished edit."));
    }

    #[test]
    fn parses_repl_cli_subcommand() {
        use clap::Parser;
        let cli = crate::cli::Cli::try_parse_from(["veritas-ide", "repl"]).unwrap();
        assert_eq!(cli.command, crate::cli::Commands::Repl);
    }
}
