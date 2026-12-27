//! Optional built-in MCP server presets and their configuration commands.
use anyhow::{anyhow, bail, ensure, Result};
use clap::{Parser, Subcommand};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use crate::config::{AppConfig, McpServerConfig};
use crate::settings;
use crate::storage::{atomic_write, display_path, read_text};

#[derive(Debug, Clone, Copy)]
pub struct McpPreset {
    pub name: &'static str,
    pub command: &'static str,
    pub args: &'static [&'static str],
    pub description: &'static str,
}

pub const MCP_PRESETS: &[McpPreset] = &[McpPreset {
    name: "rea",
    command: "npx",
    args: &["-y", "rea-agents@7.1.0", "mcp"],
    description: "REA (Reverse Engineer Anything) — open-source MIT local software & binary analysis MCP server (github.com/morluto/rea, requires Node.js)",
}];

impl McpPreset {
    pub fn config(&self) -> McpServerConfig {
        McpServerConfig {
            name: self.name.to_string(),
            transport: "stdio".to_string(),
            command: Some(self.command.to_string()),
            args: self.args.iter().map(|a| a.to_string()).collect(),
            url: None,
            enabled: true,
        }
    }
}

#[derive(Parser, Debug)]
#[command(name = "veritas-ide mcp", about = "Manage MCP servers and built-in MCP presets", after_help = "Connect to enabled servers and list their tools: veritas-ide mcp tools")]
pub struct McpCli {
    /// Root directory for the workspace (default: current directory)
    #[arg(short = 'w', long, global = true, default_value = ".")]
    pub workspace: PathBuf,

    #[arg(long, global = true, hide = true)]
    pub frontier: bool,

    #[command(subcommand)]
    pub command: Option<McpCommand>,
}

#[derive(Subcommand, Debug)]
pub enum McpCommand {
    /// List built-in MCP presets (all optional and off until enabled).
    Presets,
    /// Enable a built-in MCP preset or an existing configured server.
    Enable {
        name: String,
        /// Update global user config instead of workspace config
        #[arg(long)]
        global: bool,
    },
    /// Disable a configured MCP server, keeping its settings for later re-enabling.
    Disable {
        name: String,
        /// Update global user config instead of workspace config
        #[arg(long)]
        global: bool,
    },
    /// List configured MCP servers and whether each is enabled, without starting them.
    List {
        /// Show only the global user config
        #[arg(long)]
        global: bool,
    },
    /// Connect to enabled MCP servers and list their tools.
    Tools,
}

fn command_position(args: &[String]) -> Option<usize> {
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--workspace" | "-w" => i += 2,
            "--frontier" => i += 1,
            a if a.starts_with("--workspace=") => i += 1,
            a if a.starts_with("-w") && a.len() > 2 => i += 1,
            _ => return Some(i),
        }
    }
    None
}

pub fn handles(args: &[String]) -> bool {
    let Some(i) = command_position(args) else { return false };
    if args[i] != "mcp" {
        return false;
    }
    // Tool discovery remains in the original MCP handler.
    let mut j = i + 1;
    while j < args.len() {
        match args[j].as_str() {
            "--workspace" | "-w" => j += 2,
            "--frontier" => j += 1,
            a if a.starts_with("--workspace=") => j += 1,
            "tools" => return false,
            _ => return true,
        }
    }
    true
}

fn explicit_config() -> Option<PathBuf> {
    std::env::var("VERITAS_CONFIG")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
}

fn global_path() -> Result<PathBuf> {
    settings::global_config_path().ok_or_else(|| anyhow!("Cannot determine the global configuration path"))
}

pub fn run_from_cli() -> Result<bool> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !handles(&args) {
        return Ok(false);
    }
    let mut args = args;
    if let Some(i) = command_position(&args) {
        args.remove(i);
    }
    let cli = match McpCli::try_parse_from(std::iter::once("veritas-ide mcp".to_string()).chain(args)) {
        Ok(cli) => cli,
        Err(e) => e.exit(),
    };
    if matches!(cli.command, None | Some(McpCommand::List { global: false }))
        && std::env::var_os("VERITAS_MCP_COMMAND").is_some()
    {
        return Ok(false);
    }
    let output = execute(cli)?;
    println!("{}", output.trim_end());
    Ok(true)
}

pub fn execute(cli: McpCli) -> Result<String> {
    let command = cli.command.unwrap_or(McpCommand::List { global: false });
    match command {
        McpCommand::Presets => Ok(format_presets()),
        McpCommand::List { global } => {
            let cfg = if global {
                settings::load_stored(&global_path()?)?
            } else {
                settings::load_runtime(&cli.workspace)?
            };
            Ok(serde_json::to_string_pretty(&list_value(&cfg))?)
        }
        McpCommand::Enable { name, global } => change(&cli.workspace, &name, true, global),
        McpCommand::Disable { name, global } => change(&cli.workspace, &name, false, global),
        McpCommand::Tools => bail!("Use veritas-ide mcp tools"),
    }
}

pub fn format_presets() -> String {
    let mut lines: Vec<String> = MCP_PRESETS
        .iter()
        .map(|p| format!("{}: {}
  Command: {} {}", p.name, p.description, p.command, p.args.join(" ")))
        .collect();
    lines.push("Enable a preset with: veritas-ide mcp enable <name> [--global]".to_string());
    lines.join("\n")
}

/// Only non-sensitive fields are listed; arguments and URLs may contain credentials.
pub fn list_value(cfg: &AppConfig) -> Value {
    Value::Array(
        cfg.mcp_servers
            .iter()
            .map(|s| json!({
                "name": s.name,
                "transport": s.transport,
                "enabled": s.enabled,
                "status": if s.enabled { "enabled" } else { "disabled" },
            }))
            .collect(),
    )
}

fn change(root: &Path, name: &str, enable: bool, global: bool) -> Result<String> {
    if global {
        let path = global_path()?;
        let mut output = update_file(&path, None, name, enable)?;
        let active_override = if let Some(explicit) = explicit_config() {
            Some(explicit)
        } else if root.exists() {
            let local = crate::storage::data_path(root, "config.toml")?;
            local.exists().then_some(local)
        } else {
            None
        };
        if let Some(active) = active_override {
            if crate::storage::absolute(&active)? != crate::storage::absolute(&path)? {
                output.push_str(&format!(
                    "\nNote: this workspace currently uses {}, which takes precedence over the global configuration.",
                    display_path(&active)
                ));
            }
        }
        return Ok(output);
    }
    ensure!(root.is_dir(), "Cannot open workspace {}", root.display());
    let path = settings::config_path(root)?;
    let inherited = if explicit_config().is_none() && !path.exists() {
        settings::global_config_path().filter(|p| p.exists())
    } else {
        None
    };
    update_file(&path, inherited.as_deref(), name, enable)
}

fn is_json(path: &Path, text: &str) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    ext == "json" || (ext != "toml" && text.trim().starts_with('{'))
}

fn parse_raw(path: &Path) -> Result<(String, Value)> {
    // Validate with the same rules used at runtime. Errors never include file contents.
    settings::load_file(path)?;
    let text = read_text(path)?;
    let value = if is_json(path, &text) {
        serde_json::from_str(&text).map_err(|_| anyhow!("Invalid JSON configuration in {}", display_path(path)))?
    } else {
        let doc: toml::Value = toml::from_str(&text)
            .map_err(|_| anyhow!("Invalid TOML configuration in {}", display_path(path)))?;
        serde_json::to_value(doc)?
    };
    Ok((text, value))
}

fn render(value: &Value, json_format: bool) -> Result<String> {
    if json_format {
        Ok(serde_json::to_string_pretty(value)? + "\n")
    } else {
        settings::render(value.clone(), false)
    }
}

/// Enable or disable one server while preserving all other stored settings.
/// `inherited` supplies the initial content when the target file does not exist.
pub fn update_file(path: &Path, inherited: Option<&Path>, name: &str, enable: bool) -> Result<String> {
    ensure!(!name.trim().is_empty(), "MCP server name cannot be empty");
    let preset = MCP_PRESETS.iter().find(|p| p.name == name);
    let exists = path.exists();
    let source = if exists { Some(path) } else { inherited };
    let (original, mut doc) = match source {
        Some(p) => parse_raw(p)?,
        None => (String::new(), json!({})),
    };
    let obj = doc.as_object_mut().ok_or_else(|| anyhow!("Configuration must be an object or table"))?;
    let servers = obj
        .entry("mcp_servers")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| anyhow!("mcp_servers must be an array"))?;

    let matches: Vec<usize> = servers
        .iter()
        .enumerate()
        .filter(|(_, s)| s.get("name").and_then(Value::as_str) == Some(name))
        .map(|(i, _)| i)
        .collect();

    let mut changed = false;
    if let Some(&first) = matches.first() {
        let current = servers[first].get("enabled").and_then(Value::as_bool).unwrap_or(true);
        if current != enable {
            servers[first]["enabled"] = Value::Bool(enable);
            changed = true;
        }
        // Remove duplicate entries with the same name, keeping the first entry.
        for &i in matches.iter().skip(1).rev() {
            servers.remove(i);
            changed = true;
        }
    } else if let Some(p) = preset {
        if !enable {
            return Ok(format!("MCP server '{}' is already disabled.", name));
        }
        let mut entry = serde_json::to_value(p.config())?;
        if let Some(e) = entry.as_object_mut() {
            e.retain(|_, v| !v.is_null());
        }
        servers.push(entry);
        changed = true;
    } else {
        bail!("Unknown MCP server or preset '{}'. Run veritas-ide mcp presets to see built-in presets.", name);
    }

    let state = if enable { "enabled" } else { "disabled" };
    if !changed {
        return Ok(format!("MCP server '{}' is already {}.", name, state));
    }

    let target_json = if exists {
        is_json(path, &original)
    } else {
        path.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("json")).unwrap_or(false)
    };

    let mut output = render(&doc, target_json)?;
    // When adding a preset to an existing TOML file, append it if that preserves
    // the original text and comments and produces exactly the same configuration.
    if exists && !target_json && matches.is_empty() && enable {
        if let Some(p) = preset {
            let newline = if original.contains("\r\n") { "\r\n" } else { "\n" };
            let mut entry = serde_json::to_value(p.config())?;
            if let Some(e) = entry.as_object_mut() {
                e.retain(|_, v| !v.is_null());
            }
            let block = settings::render(json!({"mcp_servers": [entry]}), false)?;
            let mut appended = original.clone();
            if !appended.ends_with('\n') {
                appended.push_str(newline);
            }
            appended.push_str(newline);
            appended.push_str(&block.replace("\r\n", "\n").replace('\n', newline));
            if let Ok(parsed) = toml::from_str::<toml::Value>(&appended) {
                if serde_json::to_value(parsed).ok().as_ref() == Some(&doc) {
                    output = appended;
                }
            }
        }
    }

    // Validate the resulting document before replacing the user's file.
    let checked: AppConfig = if target_json {
        serde_json::from_str(&output).map_err(|_| anyhow!("Could not validate updated configuration"))?
    } else {
        toml::from_str(&output).map_err(|_| anyhow!("Could not validate updated configuration"))?
    };
    ensure!(
        checked.mcp_servers.iter().filter(|s| s.name == name).count() == 1,
        "Could not validate updated MCP configuration"
    );
    if exists {
        ensure!(read_text(path)? == original, "Configuration changed while it was being updated; try again");
    } else {
        ensure!(!path.exists(), "Configuration changed while it was being updated; try again");
    }
    atomic_write(path, output.as_bytes(), exists)?;

    let mut message = format!("MCP server '{}' {} in {}.", name, state, display_path(path));
    if enable && preset.is_some() {
        message.push_str("\nRestart Veritas IDE to connect. REA requires Node.js (including npx).");
    }
    Ok(message)
}
