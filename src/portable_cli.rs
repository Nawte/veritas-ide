//! Command-line interface for local data management.
use anyhow::{ensure, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;

use crate::portable::{self, Conflict, ExportFormat};
use crate::session::SessionStore;
use crate::templates::TemplateStore;

#[derive(Parser, Debug)]
#[command(name = "veritas-ide", version, about = "A sophisticated IDE experience powered by AI.")]
pub struct PortableCli {
    /// Root directory for the workspace (default: current directory)
    #[arg(short = 'w', long, global = true, default_value = ".")]
    pub workspace: PathBuf,

    #[command(subcommand)]
    pub command: PortableCommand,
}

#[derive(Subcommand, Debug)]
pub enum PortableCommand {
    /// Save, export, import, search, and manage sessions.
    Sessions {
        #[command(subcommand)]
        command: SessionCommand,
    },
    /// View, edit, export, and import local configuration.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Manage reusable local prompt templates.
    Templates {
        #[command(subcommand)]
        command: TemplateCommand,
    },
    /// Undo a file edit, or list available backups.
    Undo {
        /// list, last (default), or a backup ID
        action: Option<String>,
        /// Restore even if the file changed after the recorded edit
        #[arg(long)]
        force: bool,
    },
    /// Back up all sessions, templates, and configuration (without API keys) to JSON.
    ExportAll {
        output_path: PathBuf,
    },
    /// Restore a full backup. Conflicting sessions are imported as copies by default.
    ImportAll {
        input_path: PathBuf,
        /// Replace conflicting sessions and templates, and replace configuration
        #[arg(long)]
        overwrite: bool,
    },
    /// Print a shell completion script.
    Completions {
        #[arg(value_enum)]
        shell: crate::completions::Shell,
        /// Write the completion script to a file instead of standard output
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
}

#[derive(Subcommand, Debug)]
pub enum SessionCommand {
    /// List saved sessions.
    List,
    /// Create a new session.
    New,
    /// Show a saved session.
    Show { id: String },
    /// Continue a saved session with a prompt.
    Resume { id: String, prompt: String },
    /// Save a session as a portable JSON bundle.
    Save { id: String, output_path: PathBuf },
    /// Export a session as JSON or Markdown (default: inferred from extension, otherwise Markdown).
    Export {
        id: String,
        output_path: PathBuf,
        #[arg(long, value_enum)]
        format: Option<ExportFormat>,
    },
    /// Import a JSON session without overwriting existing sessions by default.
    Import {
        input_path: PathBuf,
        /// Store the imported session under this UUID
        #[arg(long, conflicts_with = "new_id")]
        id: Option<String>,
        /// Always import as a new session with a generated ID
        #[arg(long, conflicts_with = "overwrite")]
        new_id: bool,
        /// Replace an existing session with the same ID (keeps a recovery copy)
        #[arg(long)]
        overwrite: bool,
    },
    /// Search all saved sessions (case-insensitive).
    Search {
        #[arg(required = true, num_args = 1..)]
        query: Vec<String>,
    },
    /// Rename a saved session.
    Rename {
        id: String,
        #[arg(required = true, num_args = 1..)]
        new_title: Vec<String>,
    },
    /// Delete a saved session (moves it to the local .veritas/trash folder).
    Delete { id: String },
}

#[derive(Subcommand, Debug)]
pub enum ConfigCommand {
    /// Export configuration as TOML or JSON. API keys are redacted by default.
    Export {
        output_path: PathBuf,
        /// Include API keys in plain text; keep the resulting file private
        #[arg(long)]
        include_secrets: bool,
    },
    /// Import TOML or JSON configuration, preserving local keys when imported keys are redacted or empty.
    Import {
        input_path: PathBuf,
        /// Merge the supplied settings into the current configuration
        #[arg(long)]
        merge: bool,
    },
    /// Get one configuration value (secrets are redacted).
    Get { key: String },
    /// Set one configuration value, for example local.model.
    Set {
        key: String,
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
    /// Show the current configuration with secrets redacted.
    Show,
    /// Save the current configuration to the active configuration file.
    Save,
    /// Show the active configuration file path.
    Path,
}

#[derive(Subcommand, Debug)]
pub enum TemplateCommand {
    /// List saved templates.
    List,
    /// Save or update a template from text or a file.
    Save {
        name: String,
        #[arg(required_unless_present = "file", conflicts_with = "file", allow_hyphen_values = true)]
        content: Option<String>,
        /// Read template content from a file
        #[arg(long)]
        file: Option<PathBuf>,
        /// Short description of the template
        #[arg(long)]
        description: Option<String>,
    },
    /// Show a template.
    Show { name: String },
    /// Delete a template.
    Delete { name: String },
    /// Export all templates, or one template, as a JSON pack.
    Export {
        output_path: PathBuf,
        #[arg(long)]
        name: Option<String>,
    },
    /// Import a JSON template pack.
    Import {
        input_path: PathBuf,
        #[arg(long)]
        overwrite: bool,
    },
    /// Print a template with {{variable}} placeholders filled in.
    Render {
        name: String,
        /// Variable assignment in key=value form
        #[arg(long = "var")]
        variables: Vec<String>,
    },
}

/// Find the command while skipping leading global options.
fn command_position(args: &[String]) -> Option<usize> {
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--workspace" | "-w" => i += 2,
            "--frontier" => i += 1,
            a if a.starts_with("--workspace=") => i += 1,
            _ => return Some(i),
        }
    }
    None
}

pub fn handles(args: &[String]) -> bool {
    let Some(i) = command_position(args) else { return false };
    match args[i].as_str() {
        "config" | "templates" | "undo" | "export-all" | "import-all" | "completions" => true,
        "sessions" => {
            // Preserve the original handlers for existing session operations.
            let mut j = i + 1;
            while j < args.len() {
                match args[j].as_str() {
                    "--workspace" | "-w" => j += 2,
                    a if a.starts_with("--workspace=") => j += 1,
                    "--help" | "-h" | "help" => return true,
                    action => return matches!(
                        action,
                        "save" | "export" | "import" | "search" | "rename" | "delete"
                    ),
                }
            }
            false
        }
        _ => false,
    }
}

pub fn run_from_cli() -> Result<bool> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !handles(&args) {
        return Ok(false);
    }
    let mut args = args;
    if let Some(i) = command_position(&args) {
        let mut j = 0;
        while j < i {
            if args[j] == "--workspace" || args[j] == "-w" {
                j += 2;
            } else if args[j] == "--frontier" {
                args.remove(j);
                break;
            } else {
                j += 1;
            }
        }
    }
    let filtered = std::iter::once("veritas-ide".to_string()).chain(args);
    let cli = match PortableCli::try_parse_from(filtered) {
        Ok(cli) => cli,
        Err(e) => e.exit(),
    };
    let output = execute(cli)?;
    if !output.is_empty() {
        print!("{}", output);
        if !output.ends_with('\n') {
            println!();
        }
    }
    Ok(true)
}

pub fn execute(cli: PortableCli) -> Result<String> {
    if let PortableCommand::Completions { shell, output } = &cli.command {
        let script = crate::completions::generate(*shell);
        return match output {
            Some(path) => {
                crate::storage::atomic_write(path, script.as_bytes(), true)?;
                Ok(format!("Wrote completion script to {}", crate::storage::display_path(path)))
            }
            None => Ok(script),
        };
    }
    let root = cli.workspace.canonicalize()
        .map_err(|e| anyhow::anyhow!("Cannot open workspace {}: {}", cli.workspace.display(), e))?;
    match cli.command {
        PortableCommand::Sessions { command } => {
            let store = SessionStore::for_workspace(&root)?;
            match command {
                SessionCommand::List => Ok(serde_json::to_string_pretty(&store.list()?)?),
                SessionCommand::New => {
                    let cfg = crate::settings::load_runtime(&root)?;
                    let s = store.create("New session", &cfg.local.model)?;
                    Ok(serde_json::to_string_pretty(&s.summary())?)
                }
                SessionCommand::Show { id } => Ok(serde_json::to_string_pretty(store.resume_str(&id)?.entries())?),
                SessionCommand::Resume { .. } => anyhow::bail!("Use veritas-ide sessions resume ID \"prompt\" --workspace PATH"),
                SessionCommand::Save { id, output_path } => {
                    portable::export_session(&root, &store.resume_str(&id)?, &output_path, ExportFormat::Json)
                }
                SessionCommand::Export { id, output_path, format } => {
                    let format = format.unwrap_or_else(|| ExportFormat::infer(&output_path));
                    portable::export_session(&root, &store.resume_str(&id)?, &output_path, format)
                }
                SessionCommand::Import { input_path, id, new_id, overwrite } => {
                    let conflict = if overwrite {
                        Conflict::Overwrite
                    } else if new_id {
                        Conflict::Copy
                    } else {
                        Conflict::Error
                    };
                    let session = portable::import_session(&root, &input_path, id.as_deref(), conflict)?;
                    Ok(format!("Imported session {} ({})", session.id(), session.summary().title))
                }
                SessionCommand::Search { query } => {
                    Ok(portable::format_search(&portable::search(&store, &query.join(" "))?))
                }
                SessionCommand::Rename { id, new_title } => {
                    let mut session = store.resume_str(&id)?;
                    session.rename(&new_title.join(" "))?;
                    Ok(format!("Renamed session {} to {}", session.id(), session.summary().title))
                }
                SessionCommand::Delete { id } => {
                    let id = portable::parse_id(&id)?;
                    let trash = store.delete(id)?;
                    Ok(format!("Deleted session {}. Recovery copy: {}", id, crate::storage::display_path(&trash)))
                }
            }
        }
        PortableCommand::Config { command } => {
            let path = crate::settings::config_path(&root)?;
            match command {
                ConfigCommand::Export { output_path, include_secrets } =>
                    crate::settings::export(&root, &path, &output_path, include_secrets),
                ConfigCommand::Import { input_path, merge } =>
                    crate::settings::import(&path, &input_path, merge),
                ConfigCommand::Get { key } if key == "local.timeout_secs" && !path.exists() => {
                    let cfg = crate::settings::load_runtime(&root)?;
                    Ok(cfg.local.timeout_secs.to_string())
                }
                ConfigCommand::Set { key, value } if key == "local.timeout_secs" && !path.exists() => {
                    // Preserve inherited global settings when creating the first workspace config.
                    crate::config::parse_local_timeout(&value)?;
                    let initial = crate::settings::load_runtime(&root)?;
                    crate::settings::set_with_initial(&path, &key, &value, Some(initial))
                }
                ConfigCommand::Get { key } if key == "ci.context_budget_chars" && !path.exists() => {
                    let cfg = crate::settings::load_runtime(&root)?;
                    Ok(cfg.ci.context_budget_chars
                        .or(cfg.ci.inherited_context_budget_chars)
                        .unwrap_or(crate::config::CONTEXT_BUDGET_STANDARD)
                        .to_string())
                }
                ConfigCommand::Set { key, value } if key == "ci.context_budget_chars" && !path.exists() => {
                    crate::config::parse_context_budget(&value)?;
                    let initial = crate::settings::load_runtime(&root)?;
                    crate::settings::set_with_initial(&path, &key, &value, Some(initial))
                }
                ConfigCommand::Get { key } => crate::settings::get(&path, &key),
                ConfigCommand::Set { key, value } => crate::settings::set(&path, &key, &value),
                ConfigCommand::Show => crate::settings::show(&path),
                ConfigCommand::Save => {
                    let cfg = crate::settings::load_stored(&path)?;
                    crate::settings::save(&path, &cfg)?;
                    Ok(format!("Saved configuration to {}", crate::storage::display_path(&path)))
                }
                ConfigCommand::Path => Ok(crate::storage::display_path(&path)),
            }
        }
        PortableCommand::Templates { command } => {
            let store = TemplateStore::new(&root)?;
            match command {
                TemplateCommand::List => store.format_list(),
                TemplateCommand::Save { name, content, file, description } => {
                    let content = match (content, file) {
                        (Some(content), None) => content,
                        (None, Some(file)) => crate::storage::read_text(&file)?,
                        _ => anyhow::bail!("Provide template content or --file"),
                    };
                    store.save(&name, &content, description.as_deref())?;
                    Ok(format!("Saved template '{}' to {}", name, crate::storage::display_path(&store.path(&name)?)))
                }
                TemplateCommand::Show { name } => Ok(store.get(&name)?.content),
                TemplateCommand::Delete { name } => {
                    store.delete(&name)?;
                    Ok(format!("Deleted template '{}'", name))
                }
                TemplateCommand::Export { output_path, name } => store.export(&output_path, name.as_deref()),
                TemplateCommand::Import { input_path, overwrite } => store.import(&input_path, overwrite),
                TemplateCommand::Render { name, variables } =>
                    store.render(&name, &crate::templates::parse_variables(&variables)?),
            }
        }
        PortableCommand::Undo { action, force } => {
            if action.as_deref() == Some("list") {
                ensure!(!force, "--force cannot be used with undo list");
                crate::undo::format_list(&root)
            } else {
                crate::undo::undo(&root, action.as_deref(), force)
            }
        }
        PortableCommand::ExportAll { output_path } => {
            crate::bundle::export_all(&root, &crate::settings::config_path(&root)?, &output_path)
        }
        PortableCommand::ImportAll { input_path, overwrite } => {
            crate::bundle::import_all(&root, &crate::settings::config_path(&root)?, &input_path, overwrite)
        }
        PortableCommand::Completions { .. } => unreachable!(),
    }
}
