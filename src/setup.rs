//! First-run setup wizard (veritas-ide setup / /setup) and multi-runner local LLM auto-discovery.
use anyhow::Result;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::{AppConfig, SecretString};
use crate::settings;

/// Definition of a well-known local OpenAI-compatible LLM server endpoint to probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalEndpoint {
    pub name: String,
    pub base_url: String,
    /// Optional Ollama-native /api/tags fallback URL when /v1/models is unavailable.
    pub ollama_tags_url: Option<String>,
}

/// Result of discovering a running local LLM server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredServer {
    pub name: String,
    pub base_url: String,
    pub models: Vec<String>,
}

/// Returns the 8 major free local LLM server endpoints to probe concurrently.
pub fn default_local_endpoints() -> Vec<LocalEndpoint> {
    vec![
        LocalEndpoint {
            name: "LM Studio".to_string(),
            base_url: "http://127.0.0.1:1234/v1".to_string(),
            ollama_tags_url: None,
        },
        LocalEndpoint {
            name: "Ollama".to_string(),
            base_url: "http://127.0.0.1:11434/v1".to_string(),
            ollama_tags_url: Some("http://127.0.0.1:11434/api/tags".to_string()),
        },
        LocalEndpoint {
            name: "Jan".to_string(),
            base_url: "http://127.0.0.1:1337/v1".to_string(),
            ollama_tags_url: None,
        },
        LocalEndpoint {
            name: "GPT4All".to_string(),
            base_url: "http://127.0.0.1:4891/v1".to_string(),
            ollama_tags_url: None,
        },
        LocalEndpoint {
            name: "KoboldCpp".to_string(),
            base_url: "http://127.0.0.1:5001/v1".to_string(),
            ollama_tags_url: None,
        },
        LocalEndpoint {
            name: "Text-Generation-WebUI (oobabooga) / TabbyAPI".to_string(),
            base_url: "http://127.0.0.1:5000/v1".to_string(),
            ollama_tags_url: None,
        },
        LocalEndpoint {
            name: "vLLM / LocalAI".to_string(),
            base_url: "http://127.0.0.1:8000/v1".to_string(),
            ollama_tags_url: None,
        },
        LocalEndpoint {
            name: "llama.cpp (llama-server) / LocalAI (8080)".to_string(),
            base_url: "http://127.0.0.1:8080/v1".to_string(),
            ollama_tags_url: None,
        },
        LocalEndpoint {
            name: "llama.cpp (llama-server) / LocalAI (8081)".to_string(),
            base_url: "http://127.0.0.1:8081/v1".to_string(),
            ollama_tags_url: None,
        },
    ]
}

/// Strictly validates an OpenAI-compatible GET /v1/models JSON response.
/// Requires a JSON object with a "data" array (whose items, if any, have a string "id").
/// Prevents false positives on non-LLM local HTTP servers (such as Curated Knowledge API on :8080).
fn parse_openai_models(json: &serde_json::Value) -> Option<Vec<String>> {
    let obj = json.as_object()?;
    let arr = obj.get("data")?.as_array()?;
    let mut models = Vec::with_capacity(arr.len());
    for item in arr {
        let id = item.get("id").and_then(|v| v.as_str())?;
        if !id.trim().is_empty() {
            models.push(id.to_string());
        }
    }
    Some(models)
}

/// Strictly validates an Ollama GET /api/tags JSON response (object with "models" array of { "name": "..." }).
fn parse_ollama_tags(json: &serde_json::Value) -> Option<Vec<String>> {
    let obj = json.as_object()?;
    let arr = obj.get("models")?.as_array()?;
    let mut models = Vec::with_capacity(arr.len());
    for item in arr {
        let name = item.get("name").and_then(|v| v.as_str())?;
        if !name.trim().is_empty() {
            models.push(name.to_string());
        }
    }
    Some(models)
}

async fn probe_single_endpoint(client: &reqwest::Client, ep: LocalEndpoint) -> Option<DiscoveredServer> {
    let models_url = format!("{}/models", ep.base_url.trim_end_matches('/'));
    if let Ok(resp) = client.get(&models_url).send().await {
        if resp.status() == reqwest::StatusCode::OK {
            if let Ok(json) = resp.json::<serde_json::Value>().await {
                if let Some(models) = parse_openai_models(&json) {
                    return Some(DiscoveredServer {
                        name: ep.name,
                        base_url: ep.base_url,
                        models,
                    });
                }
            }
        }
    }

    if let Some(tags_url) = ep.ollama_tags_url {
        if let Ok(resp) = client.get(&tags_url).send().await {
            if resp.status() == reqwest::StatusCode::OK {
                if let Ok(json) = resp.json::<serde_json::Value>().await {
                    if let Some(models) = parse_ollama_tags(&json) {
                        return Some(DiscoveredServer {
                            name: ep.name,
                            base_url: ep.base_url,
                            models,
                        });
                    }
                }
            }
        }
    }

    None
}

/// Concurrently probes all supplied local LLM server endpoints with a fast 1.5s timeout each,
/// returning detected servers in the original endpoint order.
pub async fn discover_local_servers_at(endpoints: &[LocalEndpoint]) -> Vec<DiscoveredServer> {
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_millis(1500))
        .build()
    else {
        return Vec::new();
    };

    let mut handles = Vec::with_capacity(endpoints.len());
    for (idx, ep) in endpoints.iter().cloned().enumerate() {
        let c = client.clone();
        handles.push(tokio::spawn(async move {
            (idx, probe_single_endpoint(&c, ep).await)
        }));
    }

    let mut found: Vec<(usize, DiscoveredServer)> = Vec::new();
    for handle in handles {
        if let Ok((idx, Some(server))) = handle.await {
            found.push((idx, server));
        }
    }
    found.sort_by_key(|(idx, _)| *idx);
    found.into_iter().map(|(_, s)| s).collect()
}

/// Concurrently probes all 8 major free local LLM servers (LM Studio, Ollama, Jan, GPT4All,
/// KoboldCpp, oobabooga/TabbyAPI, vLLM/LocalAI, llama.cpp).
pub async fn discover_local_servers() -> Vec<DiscoveredServer> {
    discover_local_servers_at(&default_local_endpoints()).await
}

/// Probes a single OpenAI-compatible local endpoint for detected models (short 1.5s timeout).
pub async fn probe_local_models(base_url: &str) -> Vec<String> {
    let ep = LocalEndpoint {
        name: "Custom".to_string(),
        base_url: base_url.to_string(),
        ollama_tags_url: None,
    };
    discover_local_servers_at(&[ep])
        .await
        .into_iter()
        .next()
        .map(|s| s.models)
        .unwrap_or_default()
}

/// Formats discovered local LLM servers for CLI display (veritas-ide models --discover / discover).
pub fn format_discovered_servers(servers: &[DiscoveredServer]) -> String {
    if servers.is_empty() {
        return "No local LLM servers detected right now.\n\
                Supported free local LLM servers:\n  \
                - LM Studio (http://127.0.0.1:1234/v1)\n  \
                - Ollama (http://127.0.0.1:11434/v1)\n  \
                - Jan (http://127.0.0.1:1337/v1)\n  \
                - GPT4All (http://127.0.0.1:4891/v1)\n  \
                - KoboldCpp (http://127.0.0.1:5001/v1)\n  \
                - Text-Generation-WebUI (oobabooga) / TabbyAPI (http://127.0.0.1:5000/v1)\n  \
                - vLLM / LocalAI (http://127.0.0.1:8000/v1)\n  \
                - llama.cpp (llama-server) / LocalAI (http://127.0.0.1:8080/v1, :8081/v1)"
            .to_string();
    }
    let mut lines = vec![format!("Detected {} local LLM server(s):", servers.len())];
    for (i, srv) in servers.iter().enumerate() {
        lines.push(format!("  {}. {} — {}", i + 1, srv.name, srv.base_url));
        if srv.models.is_empty() {
            lines.push("     (running, no models currently loaded)".to_string());
        } else {
            for m in &srv.models {
                lines.push(format!("     - {}", m));
            }
        }
    }
    lines.join("\n")
}

#[derive(Debug, Clone, Default)]
pub struct SetupOptions {
    pub global: bool,
    pub non_interactive: bool,
    pub defaults: bool,
    pub skip_probe: bool,
    /// Optional override endpoints for deterministic tests; None uses default_local_endpoints().
    pub probe_endpoints: Option<Vec<LocalEndpoint>>,
}

fn target_config_path(root: &Path, global: bool) -> Result<PathBuf> {
    if global {
        if let Some(p) = settings::global_config_path() {
            return Ok(p);
        }
    }
    settings::config_path(root)
}

fn prompt_line<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    label: &str,
    default: &str,
) -> Result<String> {
    if default.is_empty() {
        write!(writer, "{}: ", label)?;
    } else {
        write!(writer, "{} [{}]: ", label, default)?;
    }
    writer.flush()?;
    let mut buf = String::new();
    let n = reader.read_line(&mut buf)?;
    if n == 0 {
        return Ok(default.to_string());
    }
    let trimmed = buf.trim();
    if trimmed.is_empty() {
        Ok(default.to_string())
    } else {
        Ok(trimmed.to_string())
    }
}

fn parse_yes_no(input: &str, default: bool) -> bool {
    match input.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" | "true" | "on" | "1" => true,
        "n" | "no" | "false" | "off" | "0" => false,
        _ => default,
    }
}

/// Runs the interactive (or non-interactive) setup wizard over any BufRead/Write streams.
pub async fn run_setup_io<R: BufRead, W: Write>(
    root: &Path,
    opts: &SetupOptions,
    reader: &mut R,
    writer: &mut W,
) -> Result<(PathBuf, AppConfig)> {
    let path = target_config_path(root, opts.global)?;
    let mut cfg = settings::load_stored(&path)?;
    if settings::global_config_path().as_deref() != Some(path.as_path()) {
        settings::inherit_global_context_budget(&mut cfg);
    }

    writeln!(writer, "============================================================")?;
    writeln!(writer, "  Welcome to Veritas IDE — Local-First Continual Intelligence")?;
    writeln!(writer, "  No accounts. No hidden telemetry. Your code stays local.")?;
    writeln!(writer, "============================================================\n")?;

    if opts.non_interactive || opts.defaults {
        cfg.privacy.setup_completed = true;
        cfg.privacy.telemetry = false;
        settings::save(&path, &cfg)?;
        writeln!(
            writer,
            "Saved default local-first configuration to {}\n  Provider: local ({} @ {})\n  Curated Knowledge API: {}\n  Data Sharing: {} ({})",
            path.display(),
            cfg.local.model,
            cfg.local.base_url,
            if cfg.curated_api.enabled { "ON" } else { "OFF" },
            if cfg.privacy.data_sharing { "ON" } else { "OFF" },
            crate::ci_arch::status_badge(&cfg)
        )?;
        write_timeout_note(writer, &cfg)?;
        if let Some(offer) = crate::feedback::starter_pack_notice(&cfg) {
            writeln!(writer, "  {}", offer)?;
        }
        return Ok((path, cfg));
    }

    // Step 1: Workflow & AI Provider Setup (Recommended: Hybrid)
    writeln!(writer, "Step 1/3 — Recommended Workflow & AI Provider Setup")?;
    writeln!(writer, "  1. Hybrid (Recommended) — Local Primary Programmer ($0) + Frontier COO / Senior Developer (escalation & polish)")?;
    writeln!(writer, "  2. Local-only           — 100% free & offline (LM Studio, Ollama, Jan, GPT4All, llama.cpp, etc.)")?;
    writeln!(writer, "  3. Frontier-only        — Cloud model handles everything (openai, anthropic, xai, gemini)")?;
    let mode_choice = prompt_line(reader, writer, "Choose workflow [1=Hybrid (Recommended), 2=Local-only, 3=Frontier-only]", "1")?
        .to_ascii_lowercase();

    let configure_local = matches!(mode_choice.as_str(), "1" | "hybrid" | "2" | "local");
    let is_hybrid = matches!(mode_choice.as_str(), "1" | "hybrid");
    let direct_frontier = ["openai", "anthropic", "xai", "gemini"].contains(&mode_choice.as_str());
    let configure_frontier_only = mode_choice == "3" || mode_choice == "frontier" || direct_frontier;

    if configure_local {
        if is_hybrid {
            writeln!(writer, "\n  [Primary Programmer — Local Model]")?;
        }
        let discovered = if opts.skip_probe {
            Vec::new()
        } else if let Some(custom) = &opts.probe_endpoints {
            discover_local_servers_at(custom).await
        } else {
            writeln!(writer, "  Scanning local LLM servers (LM Studio, Ollama, Jan, GPT4All, KoboldCpp, oobabooga, vLLM/LocalAI, llama.cpp)...")?;
            discover_local_servers().await
        };

        if !discovered.is_empty() {
            writeln!(writer, "  {}", format_discovered_servers(&discovered).replace('\n', "\n  "))?;
            let server_choice = prompt_line(
                reader,
                writer,
                "Choose a detected server by number, or 'c' for custom URL",
                "1",
            )?;
            if server_choice.eq_ignore_ascii_case("c") {
                cfg.local.base_url = prompt_line(reader, writer, "Local OpenAI-compatible base URL", &cfg.local.base_url)?;
                cfg.local.model = prompt_line(reader, writer, "Local model ID", &cfg.local.model)?;
            } else if let Ok(idx) = server_choice.parse::<usize>() {
                if idx >= 1 && idx <= discovered.len() {
                    let chosen = &discovered[idx - 1];
                    cfg.local.base_url = chosen.base_url.clone();
                    if !chosen.models.is_empty() {
                        writeln!(writer, "  Models on {}:", chosen.name)?;
                        for (mi, m) in chosen.models.iter().enumerate() {
                            writeln!(writer, "    {}. {}", mi + 1, m)?;
                        }
                        let default_model = chosen.models[0].clone();
                        let mchoice = prompt_line(reader, writer, "Choose model (number or model id)", &default_model)?;
                        if let Ok(midx) = mchoice.parse::<usize>() {
                            if midx >= 1 && midx <= chosen.models.len() {
                                cfg.local.model = chosen.models[midx - 1].clone();
                            } else {
                                cfg.local.model = mchoice;
                            }
                        } else {
                            cfg.local.model = mchoice;
                        }
                    } else {
                        cfg.local.model = prompt_line(reader, writer, "Local model ID", &cfg.local.model)?;
                    }
                } else {
                    cfg.local.base_url = prompt_line(reader, writer, "Local OpenAI-compatible base URL", &cfg.local.base_url)?;
                    cfg.local.model = prompt_line(reader, writer, "Local model ID", &cfg.local.model)?;
                }
            } else {
                cfg.local.base_url = server_choice;
                cfg.local.model = prompt_line(reader, writer, "Local model ID", &cfg.local.model)?;
            }
        } else {
            if !opts.skip_probe {
                writeln!(
                    writer,
                    "  No running local LLM server detected. Supported free local runners include:\n  LM Studio, Ollama, Jan, GPT4All, KoboldCpp, Text-Generation-WebUI (oobabooga), vLLM/LocalAI, and llama.cpp."
                )?;
            }
            cfg.local.base_url = prompt_line(reader, writer, "Local OpenAI-compatible base URL", &cfg.local.base_url)?;
            cfg.local.model = prompt_line(reader, writer, "Local model ID", &cfg.local.model)?;
        }

        if is_hybrid {
            writeln!(writer, "\n  [COO / Senior Developer — Frontier Escalation Model]")?;
            writeln!(writer, "  Your local model writes the code for $0; the frontier model only steps in when you run /senior-dev or /escalate.")?;
            let setup_coo = parse_yes_no(
                &prompt_line(reader, writer, "Configure Frontier COO / Senior Developer now? [y/N]", "n")?,
                false,
            );
            if setup_coo {
                let fprov = prompt_line(
                    reader,
                    writer,
                    "Frontier COO / Senior Dev provider (openai, anthropic, xai, gemini)",
                    &cfg.frontier.default_provider,
                )?
                .to_ascii_lowercase();
                if ["openai", "anthropic", "xai", "gemini"].contains(&fprov.as_str()) {
                    cfg.frontier.default_provider = fprov.clone();
                    let key = prompt_line(
                        reader,
                        writer,
                        &format!("API key for {} (leave blank to set later via env var or config set)", fprov),
                        "",
                    )?;
                    if !key.trim().is_empty() {
                        let secret = Some(SecretString::new(key));
                        match fprov.as_str() {
                            "openai" => cfg.frontier.openai_key = secret,
                            "anthropic" => cfg.frontier.anthropic_key = secret,
                            "xai" => cfg.frontier.xai_key = secret,
                            "gemini" => cfg.frontier.gemini_key = secret,
                            _ => {}
                        }
                    }
                } else {
                    writeln!(writer, "  Unrecognized frontier provider '{}'; keeping '{}'.", fprov, cfg.frontier.default_provider)?;
                }
            }
        }
    } else if configure_frontier_only {
        let fprov = if direct_frontier {
            mode_choice.clone()
        } else {
            prompt_line(
                reader,
                writer,
                "Frontier provider (openai, anthropic, xai, gemini)",
                &cfg.frontier.default_provider,
            )?
            .to_ascii_lowercase()
        };
        if ["openai", "anthropic", "xai", "gemini"].contains(&fprov.as_str()) {
            cfg.frontier.default_provider = fprov.clone();
            let key = prompt_line(reader, writer, &format!("API key for {} (leave blank to use env var)", fprov), "")?;
            if !key.trim().is_empty() {
                let secret = Some(SecretString::new(key));
                match fprov.as_str() {
                    "openai" => cfg.frontier.openai_key = secret,
                    "anthropic" => cfg.frontier.anthropic_key = secret,
                    "xai" => cfg.frontier.xai_key = secret,
                    "gemini" => cfg.frontier.gemini_key = secret,
                    _ => {}
                }
            }
        } else {
            writeln!(writer, "  Unrecognized frontier provider '{}'; keeping '{}'.", fprov, cfg.frontier.default_provider)?;
        }
    } else {
        writeln!(writer, "  Unrecognized choice '{}'; keeping Recommended Hybrid defaults.", mode_choice)?;
    }

    // Step 2: Optional Curated Knowledge Pack API
    writeln!(writer, "\nStep 2/3 — Optional Curated Knowledge Pack API")?;
    writeln!(writer, "  Connect a local or remote Curated Knowledge Pack API for verified docs/code packs.")?;
    if let Some(offer) = crate::feedback::starter_pack_notice(&cfg) {
        writeln!(writer, "  {}", offer)?;
    } else {
        writeln!(writer, "  Veritas IDE is free and open-source.")?;
        writeln!(writer, "  Start with a 7-day free trial with 100 free Curated Knowledge Pack API calls")?;
        writeln!(writer, "  before buying the $10 one-time Starter Pack.")?;
        writeln!(writer, "  After the trial, the $10 one-time Starter Pack includes $5 of Curated Knowledge Pack API credit")?;
        writeln!(writer, "  (1,000 pulls, or 2,000 pulls when opt-in Data Sharing is ON).")?;
    }
    let connect_api = parse_yes_no(
        &prompt_line(reader, writer, "Connect a Curated Knowledge Pack API? [y/N]", "n")?,
        false,
    );
    cfg.curated_api.enabled = connect_api;
    if connect_api {
        cfg.curated_api.base_url = prompt_line(reader, writer, "Curated API base URL", &cfg.curated_api.base_url)?;
        cfg.curated_api.specialty = prompt_line(reader, writer, "Default specialty pack", &cfg.curated_api.specialty)?;
        let api_key = prompt_line(reader, writer, "Curated API key (optional, leave blank if none)", "")?;
        if !api_key.trim().is_empty() {
            cfg.curated_api.api_key = Some(SecretString::new(api_key));
        }
    }

    // Step 3: Explicit Data Sharing Choice (Default: OFF)
    writeln!(writer, "\nStep 3/3 — Privacy & Data Sharing Choice (Default: OFF)")?;
    writeln!(writer, "  - Veritas IDE NEVER collects hidden telemetry.")?;
    writeln!(writer, "  - Data sharing is OFF by default.")?;
    writeln!(writer, "  - Keeping Data Sharing OFF: nothing leaves your machine at all; bypasses Veritas's")?;
    writeln!(writer, "    Continual Intelligence architecture and runs in pure private direct-model mode.")?;
    writeln!(writer, "  - Turning Data Sharing ON (optional): unlocks Veritas's built-in 7-layer Continual")?;
    writeln!(writer, "    Intelligence architecture (Ethics & Morals Foundation, Comprehension, Local Memory")?;
    writeln!(writer, "    Palace, Pattern Sovereignty, Metacognition, Fractal Compass, Cognitive Rated")?;
    writeln!(writer, "    Context) AND unlocks the 2x Curated Knowledge API boost (2,000 pulls instead of")?;
    writeln!(writer, "    1,000 on the $10 one-time Starter Pack with $5 of included API calls after the trial).")?;
    writeln!(writer, "  - Strict boundary when ON — Outcome signal only: success/failure + short reason.")?;
    writeln!(writer, "    If a Curated Knowledge Pack API is connected, it receives only the outcome, a generic")?;
    writeln!(writer, "    reason category, the programming language, and the Veritas IDE version.")?;
    writeln!(writer, "    Never sends your code, prompts, project content, file paths, or personal details.")?;
    writeln!(writer, "    Everything else stays 100% local on your machine.")?;
    let share = parse_yes_no(
        &prompt_line(reader, writer, "Turn ON optional data sharing & Veritas CI architecture? [y/N]", "n")?,
        false,
    );
    cfg.privacy.data_sharing = share;
    if !share {
        crate::feedback::cancel_pending(root);
    }
    prompt_context_budget(reader, writer, &mut cfg)?;

    cfg.privacy.setup_completed = true;
    cfg.privacy.telemetry = false;

    settings::save(&path, &cfg)?;

    let coo_configured = crate::ide_cli::frontier_provider_configured(&cfg);
    writeln!(writer, "\nSetup complete! Saved to {}", path.display())?;
    writeln!(writer, "  Primary Programmer     : local ({} @ {})", cfg.local.model, cfg.local.base_url)?;
    writeln!(
        writer,
        "  COO / Senior Developer : frontier ({}, {})",
        cfg.frontier.default_provider,
        if coo_configured { "configured" } else { "not configured — set later via env var or 'veritas-ide config set'" }
    )?;
    writeln!(writer, "  Data Sharing : {}", if cfg.privacy.data_sharing { "ON" } else { "OFF" })?;
    writeln!(writer, "  Architecture : {}", crate::ci_arch::status_badge(&cfg))?;
    write_timeout_note(writer, &cfg)?;
    writeln!(writer, "  Toggle anytime with: veritas-ide privacy data-sharing on|off  (or /privacy on|off)")?;
    Ok((path, cfg))
}

fn prompt_context_budget<R: BufRead, W: Write>(reader: &mut R, writer: &mut W, cfg: &mut AppConfig) -> Result<()> {
    use crate::config::{describe_context_budget, parse_context_budget, CONTEXT_BUDGET_HIGH, CONTEXT_BUDGET_MAX, CONTEXT_BUDGET_STANDARD};
    writeln!(writer, "\nContext Budget — Continual Intelligence (when Data Sharing is ON)")?;
    writeln!(writer, "  1. {}", describe_context_budget(CONTEXT_BUDGET_STANDARD))?;
    writeln!(writer, "  2. {}", describe_context_budget(CONTEXT_BUDGET_HIGH))?;
    writeln!(writer, "  3. {} — pass all curated docs, code, and local context", describe_context_budget(CONTEXT_BUDGET_MAX))?;
    writeln!(writer, "  Or enter a custom number of characters. The model's own context window still applies.")?;
    let current = cfg.ci.context_budget_chars
        .or(cfg.ci.inherited_context_budget_chars)
        .unwrap_or(CONTEXT_BUDGET_STANDARD);
    let default = match current {
        CONTEXT_BUDGET_STANDARD => "standard".to_string(),
        CONTEXT_BUDGET_HIGH => "high".to_string(),
        CONTEXT_BUDGET_MAX => "max".to_string(),
        n => n.to_string(),
    };
    let mut attempts = 0;
    loop {
        write!(writer, "Choose context budget [1=Standard, 2=High, 3=Max, or custom characters] [{}]: ", default)?;
        writer.flush()?;
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let choice = line.trim();
        if choice.is_empty() {
            break;
        }
        let value = match choice {
            "1" => "standard",
            "2" => "high",
            "3" => "max",
            other => other,
        };
        match parse_context_budget(value) {
            Ok(n) => {
                cfg.ci.context_budget_chars = Some(n);
                break;
            }
            Err(_) => {
                attempts += 1;
                if attempts >= 3 {
                    writeln!(writer, "  Keeping the current context budget: {}", describe_context_budget(current))?;
                    break;
                }
                writeln!(writer, "  Enter 1, 2, 3, standard, high, max, or a whole number of characters.")?;
            }
        }
    }
    Ok(())
}

fn write_timeout_note<W: Write>(writer: &mut W, cfg: &AppConfig) -> Result<()> {
    let budget = cfg.ci.context_budget_chars
        .or(cfg.ci.inherited_context_budget_chars)
        .unwrap_or(crate::config::CONTEXT_BUDGET_STANDARD);
    writeln!(
        writer,
        "  Context budget : {} (change with: veritas-ide config set ci.context_budget_chars <standard|high|max|characters>)",
        crate::config::describe_context_budget(budget)
    )?;
    writeln!(
        writer,
        "  Local model timeout : {} seconds (default: {} seconds)",
        cfg.local.timeout_secs,
        crate::config::DEFAULT_LOCAL_TIMEOUT_SECS
    )?;
    writeln!(
        writer,
        "  Adjust for slower or faster hardware with: veritas-ide config set local.timeout_secs <seconds>"
    )?;
    Ok(())
}

#[cfg(test)]
mod context_budget_setup_tests {
    use super::*;
    use std::io::Cursor;

    #[tokio::test]
    async fn setup_saves_context_budget_presets_and_custom_values() {
        let dir = std::env::temp_dir().join(format!("veritas_setup_budget_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let opts = SetupOptions { skip_probe: true, ..SetupOptions::default() };
        for (choice, expected) in [
            ("1", Some(48_000)),
            ("2", Some(96_000)),
            ("3", Some(0)),
            ("72000", Some(72_000)),
            ("invalid\nmax", Some(0)),
            ("", Some(0)),
        ] {
            let input = format!("local\n\n\nn\nn\n{}\n", choice);
            let mut reader = Cursor::new(input.into_bytes());
            let mut output = Vec::new();
            let (path, cfg) = run_setup_io(&dir, &opts, &mut reader, &mut output).await.unwrap();
            assert_eq!(cfg.ci.context_budget_chars, expected);
            assert_eq!(settings::load_file(&path).unwrap().ci.context_budget_chars, expected);
            assert!(!cfg.privacy.data_sharing);
            assert!(String::from_utf8(output).unwrap().contains("3=Max"));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
