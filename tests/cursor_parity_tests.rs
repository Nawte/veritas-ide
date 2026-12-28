//! Comprehensive tests for Cursor-parity IDE features, Skippy's 7-layer CI stack gate,
//! privacy/data-sharing defaults, and the first-run setup wizard.

use anyhow::Result;
use async_trait::async_trait;
use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

use veritas_ide::agent::{Agent, AgentConfig};
use veritas_ide::ci_arch::{self, CiOutcome};
use veritas_ide::config::{AppConfig, SecretString};
use veritas_ide::context_api::ContextApiClient;
use veritas_ide::mcp::McpRegistry;
use veritas_ide::mentions;
use veritas_ide::provider::{AiProvider, CompletionRequest, CompletionResponse, ProviderError, Role, TokenUsage};
use veritas_ide::rules;
use veritas_ide::runner::{self, DiffDecision};
use veritas_ide::session::SessionStore;
use veritas_ide::settings;
use veritas_ide::setup::{self, SetupOptions};
use veritas_ide::ui::Repl;
use veritas_ide::workspace::Workspace;

struct TempDir(PathBuf);
impl TempDir {
    fn new(prefix: &str) -> Self {
        let p = std::env::temp_dir().join(format!("veritas_{}_{}", prefix, Uuid::new_v4()));
        fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Capturing mock AI provider so we can inspect exact system/user prompts sent to the model.
struct CaptureProvider {
    seen: Arc<Mutex<Vec<CompletionRequest>>>,
    reply: String,
}

#[async_trait]
impl AiProvider for CaptureProvider {
    fn name(&self) -> &str {
        "capture-mock"
    }

    async fn complete(&self, request: &CompletionRequest) -> std::result::Result<CompletionResponse, ProviderError> {
        self.seen.lock().unwrap().push(request.clone());
        Ok(CompletionResponse {
            content: self.reply.clone(),
            tool_calls: Vec::new(),
            usage: TokenUsage { prompt_tokens: 0, completion_tokens: 0, total_tokens: 0 },
            model: request.model.clone(),
            latency_ms: 1,
            finish_reason: None,
        })
    }

    async fn list_models(&self) -> std::result::Result<Vec<String>, ProviderError> {
        Ok(vec!["mock-model".to_string()])
    }
}

#[test]
fn test_rules_init_discovery_and_veritasignore() -> Result<()> {
    let dir = TempDir::new("rules");
    let msg = rules::init_rules(&dir.0)?;
    assert!(msg.contains(".veritasrules"));
    assert!(msg.contains(".veritasignore"));

    fs::write(dir.0.join(".veritas/rules/rust.md"), "- Prefer Result over unwrap.\n")?;
    let loaded = rules::load_rules(&dir.0)?;
    assert_eq!(loaded.len(), 2);
    assert_eq!(loaded[0].label, ".veritasrules");
    assert_eq!(loaded[1].label, ".veritas/rules/rust.md");
    let rendered = rules::format_rules(&loaded);
    assert!(rendered.contains("Prefer Result over unwrap"));

    // .veritasignore + default .env* ignore
    fs::write(dir.0.join("keep.rs"), "fn main() {}\n")?;
    fs::write(dir.0.join("debug.log"), "noise\n")?;
    fs::write(dir.0.join(".env.local"), "SECRET=123\n")?;
    fs::create_dir_all(dir.0.join("dist"))?;
    fs::write(dir.0.join("dist/bundle.js"), "console.log(1);\n")?;

    let ws = Workspace::new(&dir.0)?;
    let files: Vec<String> = ws
        .list_files()?
        .into_iter()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .collect();
    assert!(files.iter().any(|f| f == "keep.rs"));
    assert!(!files.iter().any(|f| f == "debug.log"));
    assert!(!files.iter().any(|f| f == ".env.local"));
    assert!(!files.iter().any(|f| f.starts_with("dist/")));
    Ok(())
}

#[test]
fn test_mentions_file_folder_errors_and_ignore() -> Result<()> {
    let dir = TempDir::new("mentions");
    fs::create_dir_all(dir.0.join("src"))?;
    fs::write(dir.0.join("src/lib.rs"), "pub fn answer() -> i32 { 42 }\n")?;
    fs::write(dir.0.join(".env.secret"), "TOKEN=abc\n")?;

    // Run a command so @errors has a recorded output
    let rec = runner::run_workspace_command(&dir.0, "echo hello_mention_test")?;
    assert_eq!(rec.exit_code, 0);

    let res = mentions::resolve_mentions(
        &dir.0,
        "Check @file:src/lib.rs and @folder:src and @errors and @file:.env.secret",
    )?;
    assert_eq!(res.mentions.len(), 3);
    let ctx = res.format_context();
    assert!(ctx.contains("pub fn answer() -> i32 { 42 }"));
    assert!(ctx.contains("src/lib.rs"));
    assert!(ctx.contains("hello_mention_test"));
    assert!(!ctx.contains("TOKEN=abc"));
    assert!(res.warnings.iter().any(|w| w.contains(".env.secret")));
    Ok(())
}

#[test]
fn test_runner_and_fix_prompt() -> Result<()> {
    let dir = TempDir::new("runner");
    let fail_cmd = if cfg!(windows) { "cmd /C exit 3" } else { "exit 3" };
    let rec = runner::run_workspace_command(&dir.0, fail_cmd)?;
    assert_eq!(rec.exit_code, 3);

    let fix_prompt = runner::build_fix_prompt(&dir.0, Some("focus on exit code"))?;
    assert!(fix_prompt.contains("exited with code 3"));
    assert!(fix_prompt.contains("focus on exit code"));
    Ok(())
}

#[test]
fn test_diff_review_approve_reject_and_all() -> Result<()> {
    let mut out = Vec::new();
    let d1 = runner::review_diff_io("src/a.rs", "+new line", &mut Cursor::new("y\n"), &mut out)?;
    assert_eq!(d1, DiffDecision::Approve);

    let d2 = runner::review_diff_io("src/b.rs", "+new line", &mut Cursor::new("n\n"), &mut out)?;
    assert_eq!(d2, DiffDecision::Reject);

    let d3 = runner::review_diff_io("src/c.rs", "+new line", &mut Cursor::new("a\n"), &mut out)?;
    assert_eq!(d3, DiffDecision::ApproveAll);
    Ok(())
}

#[test]
fn test_named_checkpoints_save_list_and_restore() -> Result<()> {
    let dir = TempDir::new("checkpoint");
    fs::create_dir_all(dir.0.join("src"))?;
    fs::write(dir.0.join("src/main.rs"), "fn main() { println!(\"v1\"); }\n")?;

    let m = runner::checkpoint_save(&dir.0, "before-refactor")?;
    assert_eq!(m.name, "before-refactor");
    assert_eq!(m.files.len(), 1);

    let list = runner::checkpoint_list(&dir.0)?;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "before-refactor");

    // Mutate workspace
    fs::write(dir.0.join("src/main.rs"), "fn main() { println!(\"broken\"); }\n")?;
    assert!(fs::read_to_string(dir.0.join("src/main.rs"))?.contains("broken"));

    // Restore checkpoint
    let restored = runner::checkpoint_restore(&dir.0, "before-refactor")?;
    assert_eq!(restored, 1);
    assert!(fs::read_to_string(dir.0.join("src/main.rs"))?.contains("v1"));
    Ok(())
}

#[test]
fn test_git_helpers_on_temp_repo() -> Result<()> {
    let dir = TempDir::new("git");
    let ok = std::process::Command::new("git")
        .args(["init"])
        .current_dir(&dir.0)
        .output()?;
    if !ok.status.success() {
        return Ok(());
    }
    fs::write(dir.0.join("hello.txt"), "world\n")?;
    let status = runner::git_status(&dir.0)?;
    assert!(status.contains("hello.txt"));
    // No staged changes yet -> commit_msg_prompt returns error instead of committing
    assert!(runner::git_commit_msg_prompt(&dir.0).is_err());

    std::process::Command::new("git")
        .args(["add", "hello.txt"])
        .current_dir(&dir.0)
        .output()?;
    let prompt = runner::git_commit_msg_prompt(&dir.0)?;
    assert!(prompt.contains("hello.txt"));
    Ok(())
}

#[test]
fn test_privacy_defaults_and_curated_api_header() -> Result<()> {
    let cfg = AppConfig::default();
    assert!(!cfg.privacy.data_sharing);
    assert!(!cfg.privacy.setup_completed);
    assert!(!cfg.privacy.telemetry);
    assert!(!cfg.curated_api.enabled);

    let client_off = ContextApiClient::new("http://127.0.0.1:8080", None);
    assert_eq!(client_off.data_share_header_value(), "false");
    let client_on = ContextApiClient::new("http://127.0.0.1:8080", Some(SecretString::new("k")))
        .with_data_share_opt_in(true);
    assert_eq!(client_on.data_share_header_value(), "true");

    // Telemetry cannot be enabled via settings::set
    let dir = TempDir::new("privacy_cfg");
    let cfg_path = settings::config_path(&dir.0)?;
    assert!(settings::set(&cfg_path, "privacy.telemetry", "true").is_err());

    settings::set(&cfg_path, "privacy.data_sharing", "on")?;
    let loaded = settings::load_file(&cfg_path)?;
    assert!(loaded.privacy.data_sharing);
    assert!(!loaded.privacy.telemetry);
    Ok(())
}

#[tokio::test]
async fn test_ci_architecture_strict_data_sharing_gate_and_7_layer_order() -> Result<()> {
    let dir = TempDir::new("ci_gate");
    rules::init_rules(&dir.0)?;

    // Seed Memory Palace, Pattern Sovereignty, and Metacognition stores
    ci_arch::add_palace_entry(&dir.0, "Architecture", "Keep Veritas IDE local-first and offline-capable.", vec!["core".into()], true)?;
    ci_arch::add_pattern(&dir.0, "atomic-writes", "Always use write_atomic_with_backup for edits.", "local", true)?;
    ci_arch::add_lesson(&dir.0, "run:cargo test", "Fix borrow checker error in src/agent.rs.", true)?;

    // Pattern Sovereignty invariant: unverified claim CANNOT override walked local truth!
    assert!(ci_arch::add_pattern(&dir.0, "atomic-writes", "Use plain fs::write instead", "external", false).is_err());

    let seen = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(CaptureProvider {
        seen: seen.clone(),
        reply: "ok".to_string(),
    });

    // 1. Default OFF (privacy.data_sharing == false): MUST BYPASS CI architecture completely!
    let mut cfg = AppConfig::default();
    assert!(!cfg.privacy.data_sharing);
    let mut agent = Agent::new(provider.clone(), &dir.0, AgentConfig::default())?
        .with_app_config(cfg.clone());
    agent.run("Fix borrow checker error in src/agent.rs").await?;
    {
        let reqs = seen.lock().unwrap();
        let sys = reqs[0].messages.iter().find(|m| m.role == Role::System).unwrap();
        assert!(!sys.content.contains("LAYER 1: ETHICS & MORALS FOUNDATION"));
        assert!(!sys.content.contains("LAYER 2: COMPREHENSION"));
        assert!(!sys.content.contains("LAYER 6: FRACTAL COMPASS"));
    }

    // 2. Turn ON (privacy.data_sharing == true): MUST ENABLE all 7 layers in strict order (Ethics FIRST)!
    cfg.privacy.data_sharing = true;
    agent.set_app_config(cfg.clone());
    agent.run("Fix borrow checker error in src/agent.rs").await?;
    {
        let reqs = seen.lock().unwrap();
        let sys = &reqs[1].messages.iter().find(|m| m.role == Role::System).unwrap().content;
        let p1 = sys.find("[LAYER 1: ETHICS & MORALS FOUNDATION").expect("Layer 1 missing");
        let p2 = sys.find("[LAYER 2: COMPREHENSION]").expect("Layer 2 missing");
        let p3 = sys.find("[LAYER 3: LOCAL MEMORY PALACE]").expect("Layer 3 missing");
        let p4 = sys.find("[LAYER 4: PATTERN SOVEREIGNTY]").expect("Layer 4 missing");
        let p5 = sys.find("[LAYER 5: METACOGNITION]").expect("Layer 5 missing");
        let p6 = sys.find("[LAYER 6: FRACTAL COMPASS").expect("Layer 6 missing");
        let p7 = sys.find("[LAYER 7: COGNITIVE RATED CONTEXT").expect("Layer 7 missing");
        assert!(p1 == 0, "Ethics & Morals MUST be first in the linear thought pattern!");
        assert!(p1 < p2 && p2 < p3 && p3 < p4 && p4 < p5 && p5 < p6 && p6 < p7);
        assert!(sys.contains("atomic-writes"));
    }

    // 3. Switch back OFF (privacy.data_sharing == false): MUST immediately bypass again!
    cfg.privacy.data_sharing = false;
    agent.set_app_config(cfg.clone());
    agent.run("Explain src/agent.rs").await?;
    {
        let reqs = seen.lock().unwrap();
        let sys = &reqs[2].messages.iter().find(|m| m.role == Role::System).unwrap().content;
        assert!(!sys.contains("LAYER 1: ETHICS & MORALS FOUNDATION"));
        assert!(!sys.contains("LAYER 7: COGNITIVE RATED CONTEXT"));
    }

    // Direct CiOutcome check
    assert!(matches!(
        ci_arch::build_turn_context(&dir.0, &cfg, "hello", &[], None, None, None)?,
        CiOutcome::Bypassed
    ));
    Ok(())
}

#[tokio::test]
async fn test_setup_wizard_default_off_and_opt_in_on() -> Result<()> {
    let dir = TempDir::new("setup_wizard");

    // Case 1: Enter-only (defaults) -> data_sharing OFF, setup_completed true
    let opts = SetupOptions {
        global: false,
        non_interactive: false,
        defaults: false,
        skip_probe: true,
        probe_endpoints: None,
    };
    let mut input_off = Cursor::new("\n\n\n\n\n");
    let mut out_off = Vec::new();
    let (path, cfg_off) = setup::run_setup_io(&dir.0, &opts, &mut input_off, &mut out_off).await?;
    assert!(path.exists());
    assert!(cfg_off.privacy.setup_completed);
    assert!(!cfg_off.privacy.data_sharing);
    assert!(!cfg_off.privacy.telemetry);
    assert!(!cfg_off.curated_api.enabled);

    // Case 2: Explicitly opt in to data sharing -> data_sharing ON, CI Arch ON
    // Inputs: provider=local, base_url=default, model=default, connect_api=n, data_sharing=y
    let mut input_on = Cursor::new("local\n\n\nn\ny\n");
    let mut out_on = Vec::new();
    let (_, cfg_on) = setup::run_setup_io(&dir.0, &opts, &mut input_on, &mut out_on).await?;
    assert!(cfg_on.privacy.setup_completed);
    assert!(cfg_on.privacy.data_sharing);
    assert!(!cfg_on.privacy.telemetry);
    let rendered = String::from_utf8(out_on)?;
    assert!(rendered.contains("CI Arch: ON"));
    Ok(())
}

#[tokio::test]
async fn test_repl_privacy_ci_rules_and_status_bar() -> Result<()> {
    let dir = TempDir::new("repl_ci");
    let cfg = AppConfig::default();
    let store = SessionStore::for_workspace(&dir.0)?;
    let session = store.create("Test REPL", &cfg.local.model)?;
    let registry = Arc::new(McpRegistry::new());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = seen.clone();
    let factory = Box::new(move |_local: &veritas_ide::config::LocalModelConfig| {
        Arc::new(CaptureProvider {
            seen: seen_clone.clone(),
            reply: "done".to_string(),
        }) as Arc<dyn AiProvider>
    });

    let mut repl = Repl::new(&dir.0, cfg, session, registry, factory, true, false, false)?;
    assert!(repl.status_bar().contains("CI Arch: BYPASSED"));

    let (_, ci_off) = repl.handle_line("/ci status").await?;
    assert!(ci_off.contains("BYPASSED"));

    let (_, toggle_on) = repl.handle_line("/privacy on").await?;
    assert!(toggle_on.contains("CI Arch: ON"));
    assert!(repl.status_bar().contains("CI Arch: ON"));

    let (_, ci_on) = repl.handle_line("/ci status").await?;
    assert!(ci_on.contains("Ethics & Morals Foundation"));
    assert!(ci_on.contains("Fractal Compass"));

    let (_, init_msg) = repl.handle_line("/rules init").await?;
    assert!(init_msg.contains(".veritasrules"));

    let (_, toggle_off) = repl.handle_line("/privacy off").await?;
    assert!(toggle_off.contains("CI Arch: BYPASSED"));
    assert!(repl.status_bar().contains("CI Arch: BYPASSED"));
    Ok(())
}

#[test]
fn test_privacy_status_states_minimal_outcome_signal_boundary() {
    let cfg = AppConfig::default();
    let status = veritas_ide::ide_cli::format_privacy_status(&cfg);
    assert!(status.contains("Outcome signal only: success/failure + reason"));
    assert!(status.contains("Never sends your code, prompts, project content, file paths, or personal details"));
    assert!(status.contains("Bypassed"));
}

#[test]
fn test_global_config_fallback_and_workspace_precedence() -> Result<()> {
    let global_dir = TempDir::new("global_cfg");
    let ws_dir = TempDir::new("ws_cfg");
    let global_file = global_dir.0.join("config.toml");

    let mut gcfg = AppConfig::default();
    gcfg.local.model = "global-model-id".to_string();
    gcfg.privacy.data_sharing = true;
    settings::save(&global_file, &gcfg)?;

    std::env::set_var("VERITAS_GLOBAL_CONFIG", &global_file);
    let loaded_from_global = settings::load_runtime(&ws_dir.0)?;
    assert_eq!(loaded_from_global.local.model, "global-model-id");
    assert!(loaded_from_global.privacy.data_sharing);

    // Workspace .veritas/config.toml takes precedence over global
    let ws_file = settings::config_path(&ws_dir.0)?;
    let mut wcfg = AppConfig::default();
    wcfg.local.model = "workspace-model-id".to_string();
    wcfg.privacy.data_sharing = false;
    settings::save(&ws_file, &wcfg)?;

    let loaded_from_ws = settings::load_runtime(&ws_dir.0)?;
    std::env::remove_var("VERITAS_GLOBAL_CONFIG");
    assert_eq!(loaded_from_ws.local.model, "workspace-model-id");
    assert!(!loaded_from_ws.privacy.data_sharing);
    Ok(())
}

/// Spawns a lightweight local HTTP/1.1 mock server for deterministic discovery tests.
async fn spawn_mock_http(routes: Vec<(String, String, String)>) -> (String, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        for _ in 0..4 {
            let Ok((mut socket, _)) = listener.accept().await else { break };
            let routes_clone = routes.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let req_path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, body) = routes_clone
                    .iter()
                    .find(|(p, _, _)| p == req_path)
                    .map(|(_, st, b)| (st.as_str(), b.as_str()))
                    .unwrap_or(("404 Not Found", "{}"));
                let resp = format!(
                    "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    status,
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });
    (format!("http://127.0.0.1:{}", addr.port()), handle)
}

#[tokio::test]
async fn test_concurrent_discovery_openai_ollama_and_ignores_non_llm() -> Result<()> {
    let (openai_base, h1) = spawn_mock_http(vec![(
        "/v1/models".to_string(),
        "200 OK".to_string(),
        r#"{"object":"list","data":[{"id":"gemma-4-e4b"},{"id":"qwen3.5-4b"}]}"#.to_string(),
    )])
    .await;

    let (ollama_base, h2) = spawn_mock_http(vec![(
        "/api/tags".to_string(),
        "200 OK".to_string(),
        r#"{"models":[{"name":"llama3.2:latest"},{"name":"codellama:7b"}]}"#.to_string(),
    )])
    .await;

    let (non_llm_base, h3) = spawn_mock_http(vec![(
        "/v1/models".to_string(),
        "200 OK".to_string(),
        r#"{"ok":true,"gateway_version":"1.0","packs":[]}"#.to_string(),
    )])
    .await;

    let endpoints = vec![
        setup::LocalEndpoint {
            name: "Mock LM Studio".to_string(),
            base_url: format!("{}/v1", openai_base),
            ollama_tags_url: None,
        },
        setup::LocalEndpoint {
            name: "Mock Ollama".to_string(),
            base_url: format!("{}/v1", ollama_base),
            ollama_tags_url: Some(format!("{}/api/tags", ollama_base)),
        },
        setup::LocalEndpoint {
            name: "Non-LLM Curated API".to_string(),
            base_url: format!("{}/v1", non_llm_base),
            ollama_tags_url: None,
        },
    ];

    let found = setup::discover_local_servers_at(&endpoints).await;
    assert_eq!(found.len(), 2, "Expected exactly 2 LLM servers and 0 non-LLM false positives");
    assert_eq!(found[0].name, "Mock LM Studio");
    assert_eq!(found[0].models, vec!["gemma-4-e4b", "qwen3.5-4b"]);
    assert_eq!(found[1].name, "Mock Ollama");
    assert_eq!(found[1].base_url, format!("{}/v1", ollama_base));
    assert_eq!(found[1].models, vec!["llama3.2:latest", "codellama:7b"]);

    h1.abort();
    h2.abort();
    h3.abort();
    Ok(())
}

#[tokio::test]
async fn test_setup_wizard_picks_discovered_runner_and_model() -> Result<()> {
    let dir = TempDir::new("setup_discover");
    let (ollama_base, handle) = spawn_mock_http(vec![(
        "/api/tags".to_string(),
        "200 OK".to_string(),
        r#"{"models":[{"name":"llama3.2:latest"},{"name":"deepseek-coder:6.7b"}]}"#.to_string(),
    )])
    .await;

    let opts = SetupOptions {
        global: false,
        non_interactive: false,
        defaults: false,
        skip_probe: false,
        probe_endpoints: Some(vec![setup::LocalEndpoint {
            name: "Ollama".to_string(),
            base_url: format!("{}/v1", ollama_base),
            ollama_tags_url: Some(format!("{}/api/tags", ollama_base)),
        }]),
    };

    let mut input = Cursor::new("local\n1\n2\nn\nn\n");
    let mut output = Vec::new();
    let (_, cfg) = setup::run_setup_io(&dir.0, &opts, &mut input, &mut output).await?;
    assert_eq!(cfg.local.base_url, format!("{}/v1", ollama_base));
    assert_eq!(cfg.local.model, "deepseek-coder:6.7b");
    assert!(cfg.privacy.setup_completed);
    assert!(!cfg.privacy.data_sharing);

    handle.abort();
    Ok(())
}

#[tokio::test]
async fn test_hybrid_recommended_setup_wizard() -> Result<()> {
    let dir = TempDir::new("setup_hybrid");
    let (lm_base, handle) = spawn_mock_http(vec![(
        "/v1/models".to_string(),
        "200 OK".to_string(),
        r#"{"object":"list","data":[{"id":"google/gemma-4-e4b"},{"id":"qwen3.5-4b"}]}"#.to_string(),
    )])
    .await;

    let opts = SetupOptions {
        global: false,
        non_interactive: false,
        defaults: false,
        skip_probe: false,
        probe_endpoints: Some(vec![setup::LocalEndpoint {
            name: "LM Studio".to_string(),
            base_url: format!("{}/v1", lm_base),
            ollama_tags_url: None,
        }]),
    };

    // Inputs: mode=1 (Hybrid default), server=1, model=1 (gemma-4-e4b), configure_coo=y, provider=anthropic, key=dummy-coo-key, curated_api=n, data_sharing=n
    let mut input = Cursor::new("\n1\n1\ny\nanthropic\ndummy-coo-key\nn\nn\n");
    let mut output = Vec::new();
    let (_, cfg) = setup::run_setup_io(&dir.0, &opts, &mut input, &mut output).await?;
    assert_eq!(cfg.local.base_url, format!("{}/v1", lm_base));
    assert_eq!(cfg.local.model, "google/gemma-4-e4b");
    assert_eq!(cfg.frontier.default_provider, "anthropic");
    assert_eq!(cfg.frontier.anthropic_key.as_ref().unwrap().expose(), "dummy-coo-key");
    assert!(veritas_ide::ide_cli::frontier_provider_configured(&cfg));
    let rendered = String::from_utf8(output)?;
    assert!(rendered.contains("Primary Programmer"));
    assert!(rendered.contains("COO / Senior Developer"));
    assert!(rendered.contains("Veritas IDE is free and open-source."));
    assert!(rendered.contains("7-day free trial with 100 free Curated Knowledge Pack API calls"));
    assert!(rendered.contains("After the trial, the $10 one-time Starter Pack includes $5 of Curated Knowledge Pack API credit"));
    assert!(rendered.contains("1,000 pulls, or 2,000 pulls when opt-in Data Sharing is ON"));

    handle.abort();
    Ok(())
}

#[tokio::test]
async fn test_senior_dev_escalation_parsing_unconfigured_and_ci_lesson_gating() -> Result<()> {
    // 1. Both /senior-dev and /escalate parse cleanly
    assert_eq!(
        veritas_ide::ui::parse_command("/senior-dev check lifetimes")?,
        veritas_ide::ui::UiCommand::Escalate(Some("check lifetimes".to_string()))
    );
    assert_eq!(
        veritas_ide::ui::parse_command("/escalate")?,
        veritas_ide::ui::UiCommand::Escalate(None)
    );

    let dir = TempDir::new("senior_dev");
    let fail_cmd = if cfg!(windows) { "cmd /C exit 2" } else { "exit 2" };
    let _ = runner::run_workspace_command(&dir.0, fail_cmd)?;

    // 2. Graceful error when no frontier API key is configured
    let mut cfg = AppConfig::default();
    let err = veritas_ide::ide_cli::run_senior_dev_escalation(&dir.0, &cfg, "help fix build")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("No Frontier COO / Senior Developer API key configured"));

    // 3. When data_sharing == false (CI BYPASSED): escalation works & attaches last /run error, does NOT record CI lesson
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mock = CaptureProvider {
        seen: seen.clone(),
        reply: "Use owned String instead of &str here.".to_string(),
    };
    let reply_off = veritas_ide::ide_cli::run_senior_dev_escalation_with_provider(
        &dir.0,
        &cfg,
        &mock,
        "mock-frontier",
        "Fix lifetime error",
    )
    .await?;
    assert!(reply_off.contains("owned String"));
    assert!(seen.lock().unwrap()[0].messages[1].content.contains("Latest failing /run output"));
    assert!(ci_arch::load_lessons(&dir.0)?.lessons.is_empty());

    // 4. When data_sharing == true (CI ON): escalation records a Metacognition lesson for the local Primary Programmer
    cfg.privacy.data_sharing = true;
    let _ = veritas_ide::ide_cli::run_senior_dev_escalation_with_provider(
        &dir.0,
        &cfg,
        &mock,
        "mock-frontier",
        "Fix lifetime error",
    )
    .await?;
    let lessons = ci_arch::load_lessons(&dir.0)?.lessons;
    assert_eq!(lessons.len(), 1);
    assert_eq!(lessons[0].trigger, "escalation:senior-dev");
    assert!(lessons[0].lesson.contains("owned String"));
    Ok(())
}
