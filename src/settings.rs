//! Configuration persistence with secret redaction.
use anyhow::{anyhow, bail, ensure, Result};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

use crate::config::{AppConfig, SecretString};
use crate::storage::{atomic_write, check_export_path, data_path, display_path, read_text};

pub const REDACTED: &str = "[REDACTED]";

const SECRETS: [(&str, &str); 5] = [
    ("curated_api", "api_key"),
    ("frontier", "openai_key"),
    ("frontier", "anthropic_key"),
    ("frontier", "xai_key"),
    ("frontier", "gemini_key"),
];

fn secret_mut<'a>(cfg: &'a mut AppConfig, index: usize) -> &'a mut Option<SecretString> {
    match index {
        0 => &mut cfg.curated_api.api_key,
        1 => &mut cfg.frontier.openai_key,
        2 => &mut cfg.frontier.anthropic_key,
        3 => &mut cfg.frontier.xai_key,
        _ => &mut cfg.frontier.gemini_key,
    }
}

fn secret<'a>(cfg: &'a AppConfig, index: usize) -> Option<&'a SecretString> {
    match index {
        0 => cfg.curated_api.api_key.as_ref(),
        1 => cfg.frontier.openai_key.as_ref(),
        2 => cfg.frontier.anthropic_key.as_ref(),
        3 => cfg.frontier.xai_key.as_ref(),
        _ => cfg.frontier.gemini_key.as_ref(),
    }
}

pub fn config_path(root: &Path) -> Result<PathBuf> {
    match std::env::var_os("VERITAS_CONFIG").filter(|v| !v.to_string_lossy().trim().is_empty()) {
        Some(path) => Ok(PathBuf::from(path)),
        None => data_path(root, "config.toml"),
    }
}

/// Load the configuration used at runtime. An explicit VERITAS_CONFIG must exist;
/// the default workspace configuration is optional.
/// Returns the global per-user configuration path:
/// - VERITAS_GLOBAL_CONFIG if set (useful for testing/portable installs)
/// - %APPDATA%\VeritasIDE\config.toml on Windows
/// - $XDG_CONFIG_HOME/veritas-ide/config.toml or $HOME/.config/veritas-ide/config.toml on Unix
pub fn global_config_path() -> Option<PathBuf> {
    if let Some(override_path) = std::env::var_os("VERITAS_GLOBAL_CONFIG")
        .filter(|v| !v.to_string_lossy().trim().is_empty())
    {
        return Some(PathBuf::from(override_path));
    }
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
        {
            return Some(PathBuf::from(appdata).join("VeritasIDE").join("config.toml"));
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.to_string_lossy().trim().is_empty())
    {
        return Some(PathBuf::from(xdg).join("veritas-ide").join("config.toml"));
    }
    std::env::var_os("HOME")
        .filter(|v| !v.to_string_lossy().trim().is_empty())
        .map(|home| PathBuf::from(home).join(".config").join("veritas-ide").join("config.toml"))
}

pub fn load_runtime(root: &Path) -> Result<AppConfig> {
    let explicit = std::env::var("VERITAS_CONFIG").ok().filter(|v| !v.trim().is_empty());
    if let Some(path) = explicit {
        return AppConfig::load_from_file(Path::new(&path));
    }
    if root.exists() {
        let path = data_path(root, "config.toml")?;
        if path.exists() {
            let mut cfg = load_file(&path)?;
            inherit_global_context_budget(&mut cfg);
            return Ok(cfg);
        }
    }
    if let Some(global) = global_config_path() {
        if global.exists() {
            return load_file(&global);
        }
    }
    Ok(AppConfig::default())
}

/// Workspaces that do not choose their own context budget inherit the global one.
/// Only this context setting is inherited; privacy and credentials stay workspace-specific.
pub fn inherit_global_context_budget(cfg: &mut AppConfig) {
    cfg.ci.inherited_context_budget_chars = None;
    if cfg.ci.context_budget_chars.is_some() {
        return;
    }
    if let Some(global) = global_config_path().filter(|p| p.exists()) {
        if let Ok(global_cfg) = load_file(&global) {
            cfg.ci.inherited_context_budget_chars = global_cfg.ci.context_budget_chars;
        }
    }
}

pub fn load_stored(path: &Path) -> Result<AppConfig> {
    if path.exists() {
        load_file(path)
    } else {
        Ok(AppConfig::default())
    }
}

fn parse_document(text: &str, path: &Path) -> Result<Value> {
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    ensure!(!trimmed.is_empty(), "Configuration file is empty");
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    // Do not include parser excerpts in errors: they may contain API keys.
    if ext == "json" || (ext != "toml" && trimmed.starts_with('{')) {
        serde_json::from_str(trimmed).map_err(|e| {
            anyhow!("Invalid JSON configuration at line {}, column {}", e.line(), e.column())
        })
    } else {
        let value: toml::Value = toml::from_str(trimmed)
            .map_err(|_| anyhow!("Invalid TOML configuration in {}", path.display()))?;
        Ok(serde_json::to_value(value)?)
    }
}

pub fn load_file(path: &Path) -> Result<AppConfig> {
    let value = parse_document(&read_text(path)?, path)?;
    validate(&value)?;
    let cfg = decode(value)?;
    ensure!(cfg.local.timeout_secs > 0, "local.timeout_secs must be greater than zero");
    Ok(cfg)
}

fn decode(value: Value) -> Result<AppConfig> {
    serde_json::from_value(value).map_err(|_| anyhow!("Configuration contains a value of the wrong type or is missing a required field"))
}

fn validate(value: &Value) -> Result<()> {
    let obj = value.as_object().ok_or_else(|| anyhow!("Configuration must be an object or table"))?;
    for (section, content) in obj {
        let allowed: &[&str] = match section.as_str() {
            "local" => &["base_url", "model", "timeout_secs"],
            "curated_api" => &["enabled", "base_url", "api_key", "specialty"],
            "frontier" => &["openai_key", "anthropic_key", "xai_key", "gemini_key", "default_provider"],
            "privacy" => &["data_sharing", "setup_completed", "telemetry"],
            "ci" => &["context_budget_chars"],
            "mcp_servers" => {
                let servers = content.as_array().ok_or_else(|| anyhow!("mcp_servers must be an array"))?;
                for server in servers {
                    let s = server.as_object().ok_or_else(|| anyhow!("Each MCP server must be an object"))?;
                    for key in s.keys() {
                        ensure!(
                            ["name", "transport", "command", "args", "url", "enabled"].contains(&key.as_str()),
                            "Unknown MCP server field '{}'", key
                        );
                    }
                }
                continue;
            }
            other => bail!("Unknown configuration section '{}'", other),
        };
        let fields = content.as_object().ok_or_else(|| anyhow!("{} must be an object or table", section))?;
        for key in fields.keys() {
            ensure!(allowed.contains(&key.as_str()), "Unknown configuration key '{}.{}'", section, key);
        }
    }
    Ok(())
}

fn check_values(cfg: &AppConfig) -> Result<()> {
    ensure!(cfg.local.timeout_secs > 0, "local.timeout_secs must be greater than zero");
    ensure!(!cfg.local.model.trim().is_empty(), "local.model cannot be empty");
    ensure!(
        ["openai", "anthropic", "xai", "gemini"].contains(&cfg.frontier.default_provider.to_ascii_lowercase().as_str()),
        "frontier.default_provider must be openai, anthropic, xai, or gemini"
    );
    ensure!(
        !cfg.privacy.telemetry,
        "privacy.telemetry cannot be enabled; Veritas IDE never collects telemetry"
    );
    Ok(())
}

fn sensitive_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase().replace('-', "_");
    ["key", "token", "secret", "password", "passwd", "authorization", "credential"]
        .iter()
        .any(|part| n.contains(part))
}

fn redact_url(url: &str) -> String {
    let Ok(mut parsed) = reqwest::Url::parse(url) else {
        return url.to_string();
    };
    if !parsed.username().is_empty() {
        let _ = parsed.set_username("REDACTED");
    }
    if parsed.password().is_some() {
        let _ = parsed.set_password(Some("REDACTED"));
    }
    if parsed.query().is_some() {
        let pairs: Vec<(String, String)> = parsed.query_pairs()
            .map(|(k, v)| {
                let value = if sensitive_name(&k) { REDACTED.to_string() } else { v.to_string() };
                (k.to_string(), value)
            })
            .collect();
        parsed.query_pairs_mut().clear().extend_pairs(pairs);
    }
    parsed.to_string()
}

fn redact_args(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut redact_next = false;
    for arg in args {
        if redact_next {
            out.push(REDACTED.into());
            redact_next = false;
        } else if let Some((name, _)) = arg.split_once('=').filter(|(name, _)| sensitive_name(name)) {
            out.push(format!("{}={}", name, REDACTED));
        } else {
            out.push(if arg.contains("://") { redact_url(arg) } else { arg.clone() });
            if arg.starts_with('-') && sensitive_name(arg) {
                redact_next = true;
            }
        }
    }
    out
}

/// Convert configuration to JSON, explicitly controlling whether secrets are exposed.
pub fn to_value(cfg: &AppConfig, include_secrets: bool) -> Result<Value> {
    let mut value = serde_json::to_value(cfg)?;
    for (i, (section, key)) in SECRETS.iter().enumerate() {
        value[*section][*key] = match secret(cfg, i) {
            Some(s) if include_secrets => Value::String(s.expose().to_string()),
            Some(_) => Value::String(REDACTED.into()),
            None => Value::Null,
        };
    }
    if !include_secrets {
        for (section, key) in [("local", "base_url"), ("curated_api", "base_url")] {
            if let Some(url) = value[section][key].as_str() {
                if url.contains('@') || url.contains('?') {
                    value[section][key] = Value::String(redact_url(url));
                }
            }
        }
        for (i, server) in cfg.mcp_servers.iter().enumerate() {
            value["mcp_servers"][i]["args"] = json!(redact_args(&server.args));
            if let Some(url) = &server.url {
                if url.contains('@') || url.contains('?') {
                    value["mcp_servers"][i]["url"] = Value::String(redact_url(url));
                }
            }
        }
    }
    Ok(value)
}

fn strip_nulls(value: Value) -> Option<Value> {
    match value {
        Value::Null => None,
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                if let Some(v) = strip_nulls(v) {
                    out.insert(k, v);
                }
            }
            Some(Value::Object(out))
        }
        Value::Array(items) => Some(Value::Array(items.into_iter().filter_map(strip_nulls).collect())),
        other => Some(other),
    }
}

pub fn render(value: Value, json_format: bool) -> Result<String> {
    if json_format {
        Ok(serde_json::to_string_pretty(&value)? + "\n")
    } else {
        let value = strip_nulls(value).unwrap_or_else(|| json!({}));
        toml::to_string_pretty(&value).map_err(|_| anyhow!("Could not serialize configuration as TOML"))
    }
}

pub fn save(path: &Path, cfg: &AppConfig) -> Result<()> {
    let text = render(to_value(cfg, true)?, false)?;
    atomic_write(path, text.as_bytes(), true)
}

pub fn export(root: &Path, path: &Path, output: &Path, include_secrets: bool) -> Result<String> {
    check_export_path(root, output)?;
    ensure!(
        crate::storage::absolute(path)? != crate::storage::absolute(output)?,
        "Export output must differ from the active configuration"
    );
    let cfg = load_stored(path)?;
    let is_json = output.extension().and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("json")).unwrap_or(false);
    let text = render(to_value(&cfg, include_secrets)?, is_json)?;
    atomic_write(output, text.as_bytes(), true)?;
    Ok(format!(
        "Exported configuration to {} ({})",
        display_path(output),
        if include_secrets { "WARNING: includes API keys" } else { "API keys redacted" }
    ))
}

fn is_placeholder(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty() || s.trim() == REDACTED,
        _ => false,
    }
}

fn merge_values(base: &mut Value, incoming: Value) {
    match (base, incoming) {
        (Value::Object(base), Value::Object(incoming)) => {
            for (key, value) in incoming {
                match base.get_mut(&key) {
                    Some(existing) => merge_values(existing, value),
                    None => {
                        base.insert(key, value);
                    }
                }
            }
        }
        (base, incoming) => *base = incoming,
    }
}

/// Build the resulting configuration without writing it.
pub fn prepare_import(current: &AppConfig, incoming: Value, merge: bool) -> Result<AppConfig> {
    validate(&incoming)?;
    let mut result = if merge {
        let mut base = to_value(current, true)?;
        merge_values(&mut base, incoming.clone());
        base
    } else {
        incoming.clone()
    };
    // MCP servers imported without an args field are accepted as having no arguments.
    if let Some(servers) = result.get_mut("mcp_servers").and_then(Value::as_array_mut) {
        for server in servers {
            if let Some(obj) = server.as_object_mut() {
                obj.entry("args").or_insert_with(|| json!([]));
            }
        }
    }
    for (i, (section, key)) in SECRETS.iter().enumerate() {
        let imported = incoming.get(*section).and_then(|s| s.get(*key));
        if is_placeholder(imported) {
            if result.get(*section).is_none() {
                result[*section] = json!({});
            }
            result[*section][*key] = match secret(current, i) {
                Some(s) => Value::String(s.expose().into()),
                None => Value::Null,
            };
        }
    }
    let mut cfg = decode(result)?;

    // Restore redacted URLs and MCP arguments from the matching local configuration.
    if cfg.local.base_url != current.local.base_url
        && cfg.local.base_url == redact_url(&current.local.base_url)
    {
        cfg.local.base_url = current.local.base_url.clone();
    }
    if cfg.curated_api.base_url != current.curated_api.base_url
        && cfg.curated_api.base_url == redact_url(&current.curated_api.base_url)
    {
        cfg.curated_api.base_url = current.curated_api.base_url.clone();
    }
    for server in &mut cfg.mcp_servers {
        if let Some(local) = current.mcp_servers.iter().find(|s| s.name == server.name) {
            if server.args == redact_args(&local.args) {
                server.args = local.args.clone();
            }
            if let (Some(imported), Some(original)) = (&server.url, &local.url) {
                if imported != original && *imported == redact_url(original) {
                    server.url = Some(original.clone());
                }
            }
        }
    }
    check_values(&cfg)?;
    Ok(cfg)
}

pub fn import(path: &Path, input: &Path, merge: bool) -> Result<String> {
    let incoming = parse_document(&read_text(input)?, input)?;
    let current = load_stored(path)?;
    let cfg = prepare_import(&current, incoming, merge)?;
    save(path, &cfg)?;
    Ok(format!(
        "Imported configuration into {} ({})",
        display_path(path),
        if merge { "merged" } else { "replaced" }
    ))
}

pub fn show(path: &Path) -> Result<String> {
    render(to_value(&load_stored(path)?, false)?, false)
}

fn lookup<'a>(value: &'a Value, key: &str) -> Result<&'a Value> {
    let mut current = value;
    for part in key.split('.') {
        current = match current {
            Value::Object(map) => map.get(part),
            Value::Array(items) => part.parse::<usize>().ok().and_then(|i| items.get(i)),
            _ => None,
        }.ok_or_else(|| anyhow!("Unknown configuration key '{}'", key))?;
    }
    Ok(current)
}

pub fn get(path: &Path, key: &str) -> Result<String> {
    if key == "ci.context_budget_chars" {
        let mut cfg = load_stored(path)?;
        if global_config_path().as_deref() != Some(path) {
            inherit_global_context_budget(&mut cfg);
        }
        return Ok(cfg.ci.context_budget_chars
            .or(cfg.ci.inherited_context_budget_chars)
            .unwrap_or(crate::config::CONTEXT_BUDGET_STANDARD)
            .to_string());
    }
    let value = to_value(&load_stored(path)?, false)?;
    let found = lookup(&value, key)?;
    Ok(match found {
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other)?,
    })
}

pub fn set(path: &Path, key: &str, input: &str) -> Result<String> {
    set_with_initial(path, key, input, None)
}

/// Set a value, optionally seeding a new configuration file from inherited settings.
pub fn set_with_initial(path: &Path, key: &str, input: &str, initial: Option<AppConfig>) -> Result<String> {
    let mut cfg = match initial {
        Some(cfg) if !path.exists() => cfg,
        _ => load_stored(path)?,
    };
    if let Some(i) = SECRETS.iter().position(|(s, k)| key == format!("{}.{}", s, k)) {
        ensure!(input != REDACTED, "Cannot set an API key to the redaction placeholder");
        *secret_mut(&mut cfg, i) = if input.is_empty() {
            None
        } else {
            Some(SecretString::new(input))
        };
    } else {
        let mut value = to_value(&cfg, true)?;
        let parsed = match key {
            "local.timeout_secs" => json!(crate::config::parse_local_timeout(input)?),
            "ci.context_budget_chars" => json!(crate::config::parse_context_budget(input)?),
            "curated_api.enabled" | "privacy.data_sharing" | "privacy.setup_completed" | "privacy.telemetry" => {
                let b = match input.trim().to_ascii_lowercase().as_str() {
                    "true" | "1" | "on" | "yes" => true,
                    "false" | "0" | "off" | "no" => false,
                    _ => bail!("{} must be true/false (or on/off)", key),
                };
                json!(b)
            }
            "local.base_url" | "local.model" | "curated_api.base_url"
            | "curated_api.specialty" | "frontier.default_provider" => Value::String(input.to_string()),
            "mcp_servers" => serde_json::from_str(input)
                .map_err(|_| anyhow!("mcp_servers must be a JSON array"))?,
            _ => {
                let parts: Vec<&str> = key.split('.').collect();
                if parts.len() == 3 && parts[0] == "mcp_servers" {
                    let index: usize = parts[1].parse().map_err(|_| anyhow!("Unknown configuration key '{}'", key))?;
                    let field = parts[2];
                    ensure!(["name", "transport", "command", "args", "url", "enabled"].contains(&field), "Unknown configuration key '{}'", key);
                    let server = value["mcp_servers"].get_mut(index)
                        .ok_or_else(|| anyhow!("Unknown configuration key '{}'", key))?;
                    server[field] = if field == "enabled" {
                        match input.trim().to_ascii_lowercase().as_str() {
                            "true" | "on" | "yes" | "1" => Value::Bool(true),
                            "false" | "off" | "no" | "0" => Value::Bool(false),
                            _ => bail!("enabled must be true or false"),
                        }
                    } else if field == "args" {
                        serde_json::from_str(input).map_err(|_| anyhow!("MCP args must be a JSON array of strings"))?
                    } else if input.is_empty() && ["command", "url"].contains(&field) {
                        Value::Null
                    } else {
                        Value::String(input.to_string())
                    };
                    validate(&value)?;
                    cfg = decode(value)?;
                    check_values(&cfg)?;
                    save(path, &cfg)?;
                    return Ok(format!("Set {} in {}", key, display_path(path)));
                }
                bail!("Unknown configuration key '{}'", key);
            }
        };
        let parts: Vec<&str> = key.split('.').collect();
        if parts.len() == 2 && parts[0] == "ci" && value.get("ci").is_none() {
            value["ci"] = json!({});
        }
        if parts.len() == 1 {
            value[parts[0]] = parsed;
        } else {
            value[parts[0]][parts[1]] = parsed;
        }
        validate(&value)?;
        cfg = decode(value)?;
    }
    check_values(&cfg)?;
    save(path, &cfg)?;
    Ok(format!("Set {} in {}", key, display_path(path)))
}

/// Add credentials from the environment for runtime use only.
pub fn apply_runtime_env(cfg: &mut AppConfig) {
    cfg.apply_env_overrides();
    let env = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    if let Some(url) = env("LOCAL_BASE_URL") {
        cfg.local.base_url = url;
    }
    if let Some(model) = env("LOCAL_MODEL") {
        cfg.local.model = model;
    }
    for (slot, names) in [
        (&mut cfg.frontier.openai_key, &["OPENAI_API_KEY"][..]),
        (&mut cfg.frontier.anthropic_key, &["ANTHROPIC_API_KEY"][..]),
        (&mut cfg.frontier.xai_key, &["XAI_API_KEY"][..]),
        (&mut cfg.frontier.gemini_key, &["GEMINI_API_KEY", "GOOGLE_API_KEY"][..]),
    ] {
        if slot.is_none() {
            if let Some(key) = names.iter().find_map(|name| env(name)) {
                *slot = Some(SecretString::new(key));
            }
        }
    }
}
