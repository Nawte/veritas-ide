use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use veritas_ide::config::{AppConfig, McpServerConfig, SecretString};
use veritas_ide::mcp::McpRegistry;
use veritas_ide::portable::{self, Conflict, ExportFormat};
use veritas_ide::provider::{
    AiProvider, CompletionRequest, CompletionResponse, Message, ProviderError, Role, ToolCall,
};
use veritas_ide::session::SessionStore;
use veritas_ide::templates::TemplateStore;
use veritas_ide::ui::{parse_command, PortableSlash, Repl, UiCommand};
use veritas_ide::{bundle, settings, undo, Workspace};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("veritas_portable_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&p).unwrap();
        Self(p.canonicalize().unwrap())
    }
    fn p(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn ws(&self, name: &str) -> PathBuf {
        let p = self.p(name);
        fs::create_dir_all(&p).unwrap();
        p
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run(ws: &Path, args: &[&str]) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_veritas-ide"));
    c.arg("--workspace").arg(ws).args(args).current_dir(ws);
    for name in [
        "VERITAS_CONFIG", "VERITAS_SESSION", "VERITAS_MCP_COMMAND",
        "LOCAL_BASE_URL", "LOCAL_MODEL", "LOCAL_TIMEOUT_SECS",
        "FRONTIER_DEFAULT_PROVIDER", "CURATED_API_KEY",
        "OPENAI_API_KEY", "ANTHROPIC_API_KEY", "XAI_API_KEY",
        "GEMINI_API_KEY", "GOOGLE_API_KEY",
    ] {
        c.env_remove(name);
    }
    c.output().unwrap()
}

fn ok(ws: &Path, args: &[&str]) -> String {
    let o = run(ws, args);
    assert!(
        o.status.success(),
        "{:?} failed: {} {}",
        args,
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8(o.stdout).unwrap()
}

fn fails(ws: &Path, args: &[&str]) -> String {
    let o = run(ws, args);
    assert!(!o.status.success(), "{:?} unexpectedly succeeded", args);
    String::from_utf8_lossy(&o.stderr).to_string()
}

fn populated(ws: &Path) -> veritas_ide::session::Session {
    let store = SessionStore::for_workspace(ws).unwrap();
    let mut s = store.create("Rust conversation", "test-model").unwrap();
    s.set_active_provider("local");
    s.append_message(Message::user("Find the unique needle in my project")).unwrap();
    s.append_message(Message::assistant(
        "Reading the file.",
        vec![ToolCall {
            id: "call-1".into(),
            name: "read_file".into(),
            arguments: json!({"path":"src/main.rs"}),
        }],
    )).unwrap();
    s.append_message(Message::tool(
        Role::Tool,
        json!({"content":"tool output with \u{60}\u{60}\u{60} fences"}).to_string(),
        Some("call-1".into()),
    )).unwrap();
    s.append_message(Message::assistant("Finished.", vec![])).unwrap();
    s
}

fn secret_config() -> AppConfig {
    let mut c = AppConfig::default();
    c.curated_api.api_key = Some(SecretString::new("dummy-curated-secret"));
    c.frontier.openai_key = Some(SecretString::new("dummy-openai-secret"));
    c.frontier.anthropic_key = Some(SecretString::new("dummy-anthropic-secret"));
    c.frontier.xai_key = Some(SecretString::new("dummy-xai-secret"));
    c.frontier.gemini_key = Some(SecretString::new("dummy-gemini-secret"));
    c
}

#[test]
fn session_json_save_export_and_import_round_trip() {
    let t = Temp::new();
    let a = t.ws("a");
    let b = t.ws("b");
    let s = populated(&a);
    let id = s.id().to_string();
    let saved = t.p("saved.json");
    let exported = t.p("exported.json");

    ok(&a, &["sessions", "save", &id, saved.to_str().unwrap()]);
    ok(&a, &["sessions", "export", &id, exported.to_str().unwrap(), "--format", "json"]);
    assert_eq!(portable::read_session(&saved).unwrap(), s.entries());
    assert_eq!(portable::read_session(&exported).unwrap(), s.entries());

    ok(&b, &["sessions", "import", saved.to_str().unwrap()]);
    let restored = SessionStore::for_workspace(&b).unwrap().resume(s.id()).unwrap();
    assert_eq!(restored.entries(), s.entries());

    fails(&b, &["sessions", "import", saved.to_str().unwrap()]);
    let new_id = uuid::Uuid::new_v4().to_string();
    ok(&b, &["sessions", "import", saved.to_str().unwrap(), "--id", &new_id]);
    ok(&b, &["sessions", "import", saved.to_str().unwrap(), "--new-id"]);
    let store = SessionStore::for_workspace(&b).unwrap();
    assert_eq!(store.list().unwrap().len(), 3);
    assert_eq!(store.resume_str(&new_id).unwrap().messages(), s.messages());

    let mut changed = store.resume(s.id()).unwrap();
    changed.rename("Changed").unwrap();
    ok(&b, &["sessions", "import", saved.to_str().unwrap(), "--overwrite"]);
    assert_eq!(store.resume(s.id()).unwrap().entries(), s.entries());
    assert_eq!(fs::read_dir(b.join(".veritas/trash")).unwrap().count(), 1);
}

#[test]
fn markdown_export_contains_conversation_metadata_and_tools() {
    let t = Temp::new();
    let a = t.ws("a");
    let s = populated(&a);
    let id = s.id().to_string();
    for (name, extra) in [
        ("one.md", vec![]),
        ("two", vec!["--format", "md"]),
        ("three.txt", vec!["--format", "markdown"]),
    ] {
        let path = t.p(name);
        let mut args = vec!["sessions", "export", id.as_str(), path.to_str().unwrap()];
        args.extend(extra);
        ok(&a, &args);
        let md = fs::read_to_string(path).unwrap();
        for expected in [
            "# Rust conversation",
            "test-model",
            "local",
            "unique needle",
            "Tool call: read_file",
            "Tool output for call-1",
            "tool output",
            &s.entries()[0].timestamp.to_rfc3339(),
        ] {
            assert!(md.contains(expected), "missing {} in {}", expected, md);
        }
    }
    fails(&a, &["sessions", "export", &id, t.p("x").to_str().unwrap(), "--format", "pdf"]);
}

#[test]
fn invalid_session_imports_and_internal_exports_are_rejected() {
    let t = Temp::new();
    let a = t.ws("a");
    let s = populated(&a);
    let mut bundle = portable::SessionBundle::from_session(&s);
    bundle.entries[1].sequence = 99;
    let bad = t.p("bad.json");
    fs::write(&bad, serde_json::to_vec(&bundle).unwrap()).unwrap();
    let store = SessionStore::for_workspace(&a).unwrap();
    assert!(portable::import_session(&a, &bad, None, Conflict::Overwrite).is_err());
    assert_eq!(store.resume(s.id()).unwrap().entries(), s.entries());

    assert!(portable::export_session(&a, &s, s.path(), ExportFormat::Json).is_err());
    assert!(portable::import_session(&a, &bad, Some("../escape"), Conflict::Error).is_err());

    let copy = t.p("legacy.jsonl");
    fs::copy(s.path(), &copy).unwrap();
    assert_eq!(portable::read_session(&copy).unwrap(), s.entries());
}

#[test]
fn sessions_search_rename_show_and_delete() {
    let t = Temp::new();
    let a = t.ws("a");
    let mut s = populated(&a);
    s.close().unwrap();
    let id = s.id().to_string();

    let found = ok(&a, &["sessions", "search", "UNIQUE NEEDLE"]);
    assert!(found.contains(&id));
    assert!(found.contains("Rust conversation"));
    assert!(found.contains("unique needle"));
    assert!(ok(&a, &["sessions", "search", "read_file"]).contains(&id));
    assert!(ok(&a, &["sessions", "search", "absent phrase"]).contains("No matching sessions"));

    ok(&a, &["sessions", "rename", &id, "Renamed", "session"]);
    let store = SessionStore::for_workspace(&a).unwrap();
    let renamed = store.resume(s.id()).unwrap();
    assert_eq!(renamed.summary().title, "Renamed session");
    assert!(renamed.summary().closed);
    assert!(ok(&a, &["sessions", "show", &id]).contains("Renamed session"));
    fails(&a, &["sessions", "rename", &id, " "]);

    ok(&a, &["sessions", "delete", &id]);
    assert!(store.list().unwrap().is_empty());
    fails(&a, &["sessions", "show", &id]);
    fails(&a, &["sessions", "delete", &id]);
}

#[test]
fn config_export_redacts_secrets_and_import_preserves_them() {
    let t = Temp::new();
    let a = t.ws("a");
    let cfg_path = a.join(".veritas/config.toml");
    let mut cfg = secret_config();
    cfg.mcp_servers.push(McpServerConfig {
        name: "demo".into(),
        transport: "stdio".into(),
        command: Some("demo".into()),
        args: vec!["--api-key".into(), "dummy-mcp-secret".into()],
        url: Some("https://user:dummy-password@example.com/mcp?token=dummy-token".into()),
        enabled: true,
    });
    settings::save(&cfg_path, &cfg).unwrap();

    for name in ["safe.toml", "safe.json"] {
        let out = t.p(name);
        ok(&a, &["config", "export", out.to_str().unwrap()]);
        let text = fs::read_to_string(&out).unwrap();
        assert!(!text.contains("dummy-"), "secret leaked: {}", name);
        assert!(text.contains("[REDACTED]"));
        ok(&a, &["config", "import", out.to_str().unwrap()]);
        let loaded = settings::load_file(&cfg_path).unwrap();
        assert_eq!(settings::to_value(&loaded, true).unwrap(), settings::to_value(&cfg, true).unwrap());
    }

    let private = t.p("private.json");
    ok(&a, &["config", "export", private.to_str().unwrap(), "--include-secrets"]);
    let value: Value = serde_json::from_str(&fs::read_to_string(private).unwrap()).unwrap();
    assert_eq!(value["frontier"]["openai_key"], "dummy-openai-secret");

    let shown = ok(&a, &["config", "show"]);
    assert!(!shown.contains("dummy-"));
    assert_eq!(ok(&a, &["config", "get", "frontier.openai_key"]).trim(), "[REDACTED]");
}

#[test]
fn config_merge_set_and_validation() {
    let t = Temp::new();
    let a = t.ws("a");
    let path = a.join(".veritas/config.toml");
    settings::save(&path, &secret_config()).unwrap();

    ok(&a, &["config", "set", "local.timeout_secs", "45"]);
    ok(&a, &["config", "set", "curated_api.specialty", "python"]);
    let incoming = t.p("incoming.toml");
    fs::write(&incoming, "[local]\nmodel = \"merged-model\"\n\n[frontier]\nopenai_key = \"\"\n").unwrap();
    ok(&a, &["config", "import", incoming.to_str().unwrap(), "--merge"]);

    let c = settings::load_file(&path).unwrap();
    assert_eq!(c.local.model, "merged-model");
    assert_eq!(c.local.timeout_secs, 45);
    assert_eq!(c.curated_api.specialty, "python");
    assert_eq!(c.frontier.openai_key.unwrap().expose(), "dummy-openai-secret");

    let status: Value = serde_json::from_str(&ok(&a, &["status"])).unwrap();
    assert_eq!(status["local_model"], "merged-model");

    ok(&a, &["config", "import", incoming.to_str().unwrap()]);
    let c = settings::load_file(&path).unwrap();
    assert_eq!(c.local.timeout_secs, 300);
    assert_eq!(c.curated_api.specialty, "rust");
    assert_eq!(c.frontier.xai_key.unwrap().expose(), "dummy-xai-secret");

    let before = fs::read(&path).unwrap();
    fails(&a, &["config", "set", "local.timeout_secs", "invalid"]);
    fails(&a, &["config", "set", "local.unknown", "1"]);
    fails(&a, &["config", "get", "missing.key"]);
    fs::write(&incoming, "[frontier]\nopenai_key = \"dummy-leaked\n").unwrap();
    let error = fails(&a, &["config", "import", incoming.to_str().unwrap()]);
    assert!(!error.contains("dummy-leaked"));
    fs::write(&incoming, "[unknown]\nvalue = 1\n").unwrap();
    fails(&a, &["config", "import", incoming.to_str().unwrap()]);
    assert_eq!(fs::read(&path).unwrap(), before);

    ok(&a, &["config", "set", "frontier.openai_key", ""]);
    assert!(settings::load_file(&path).unwrap().frontier.openai_key.is_none());
}

#[test]
fn templates_save_export_import_render_and_delete() {
    let t = Temp::new();
    let a = t.ws("a");
    let b = t.ws("b");
    ok(&a, &["templates", "save", "review", "Review {{file}} carefully.", "--description", "Code review"]);
    let source = t.p("prompt.txt");
    fs::write(&source, "Write tests for this module.\n").unwrap();
    ok(&a, &["templates", "save", "tests", "--file", source.to_str().unwrap()]);
    assert!(ok(&a, &["templates", "list"]).contains("Code review"));
    assert!(ok(&a, &["templates", "show", "review"]).contains("Review {{file}}"));
    assert_eq!(
        ok(&a, &["templates", "render", "review", "--var", "file=main.rs"]).trim(),
        "Review main.rs carefully."
    );

    let pack = t.p("pack.json");
    ok(&a, &["templates", "export", pack.to_str().unwrap()]);
    ok(&b, &["templates", "import", pack.to_str().unwrap()]);
    assert_eq!(
        TemplateStore::new(&a).unwrap().list().unwrap(),
        TemplateStore::new(&b).unwrap().list().unwrap()
    );

    ok(&b, &["templates", "save", "review", "Different content"]);
    fails(&b, &["templates", "import", pack.to_str().unwrap()]);
    assert_eq!(TemplateStore::new(&b).unwrap().get("review").unwrap().content, "Different content");
    ok(&b, &["templates", "import", pack.to_str().unwrap(), "--overwrite"]);
    assert_eq!(TemplateStore::new(&b).unwrap().get("review").unwrap().content, "Review {{file}} carefully.");

    let single = t.p("single.json");
    ok(&a, &["templates", "export", single.to_str().unwrap(), "--name", "tests"]);
    let value: Value = serde_json::from_str(&fs::read_to_string(single).unwrap()).unwrap();
    assert_eq!(value["templates"].as_array().unwrap().len(), 1);

    ok(&a, &["templates", "delete", "review"]);
    fails(&a, &["templates", "show", "review"]);
    fails(&a, &["templates", "save", "../escape", "bad"]);
    fails(&a, &["templates", "save", "CON", "bad"]);
}

#[test]
fn undo_restores_modified_and_created_files() {
    let t = Temp::new();
    let a = t.ws("a");
    assert!(ok(&a, &["undo", "list"]).contains("No file backups"));
    fs::write(a.join("a.txt"), "original").unwrap();
    let ws = Workspace::new(&a).unwrap();
    ws.write_atomic_with_backup("a.txt", "first").unwrap();
    ws.write_atomic_with_backup("a.txt", "second").unwrap();
    ws.write_atomic_with_backup("new.txt", "created").unwrap();

    let backups = undo::list(&a).unwrap();
    assert_eq!(backups.len(), 3);
    assert!(ok(&a, &["undo", "list"]).contains(&backups[0].id));

    ok(&a, &["undo", "last"]);
    assert!(!a.join("new.txt").exists());

    fails(&a, &["undo", &backups[2].id]);
    assert_eq!(fs::read_to_string(a.join("a.txt")).unwrap(), "second");

    ok(&a, &["undo", &backups[1].id]);
    assert_eq!(fs::read_to_string(a.join("a.txt")).unwrap(), "first");
    ok(&a, &["undo"]);
    assert_eq!(fs::read_to_string(a.join("a.txt")).unwrap(), "original");
    assert!(ok(&a, &["undo"]).contains("Nothing to undo"));
    fails(&a, &["undo", &backups[0].id]);
}

#[tokio::test]
async fn agent_writes_are_backed_up_and_forced_undo_preserves_changes() {
    let t = Temp::new();
    let a = t.ws("a");
    let config = veritas_ide::AgentConfig {
        allow_writes: true,
        ..Default::default()
    };
    let mut agent = veritas_ide::Agent::new(Arc::new(Mock), &a, config).unwrap();
    agent.execute_tool("write_file", &json!({"path":"x.txt","content":"one"})).await.unwrap();
    agent.execute_tool("replace_in_file", &json!({"path":"x.txt","old":"one","new":"two"})).await.unwrap();

    assert_eq!(undo::list(&a).unwrap().len(), 2);
    fs::write(a.join("x.txt"), "manual change").unwrap();
    fails(&a, &["undo", "last"]);
    ok(&a, &["undo", "last", "--force"]);
    assert_eq!(fs::read_to_string(a.join("x.txt")).unwrap(), "one");
    let trash: Vec<_> = fs::read_dir(a.join(".veritas/trash")).unwrap().collect();
    assert_eq!(trash.len(), 1);
    assert_eq!(fs::read_to_string(trash[0].as_ref().unwrap().path()).unwrap(), "manual change");
}

#[test]
fn full_bundle_round_trip_is_secret_safe_and_non_destructive() {
    let t = Temp::new();
    let a = t.ws("a");
    let b = t.ws("b");
    let s = populated(&a);
    let mut cfg = secret_config();
    cfg.local.model = "bundle-model".into();
    settings::save(&a.join(".veritas/config.toml"), &cfg).unwrap();
    TemplateStore::new(&a).unwrap().save("hello", "Hello {{name}}", None).unwrap();

    let out = t.p("all.json");
    ok(&a, &["export-all", out.to_str().unwrap()]);
    let text = fs::read_to_string(&out).unwrap();
    assert!(!text.contains("dummy-"));

    let mut local = AppConfig::default();
    local.frontier.openai_key = Some(SecretString::new("dummy-destination-key"));
    let bcfg = b.join(".veritas/config.toml");
    settings::save(&bcfg, &local).unwrap();

    ok(&b, &["import-all", out.to_str().unwrap()]);
    let store = SessionStore::for_workspace(&b).unwrap();
    assert_eq!(store.resume(s.id()).unwrap().entries(), s.entries());
    assert_eq!(TemplateStore::new(&b).unwrap().list().unwrap(), TemplateStore::new(&a).unwrap().list().unwrap());
    let restored = settings::load_file(&bcfg).unwrap();
    assert_eq!(restored.local.model, "bundle-model");
    assert_eq!(restored.frontier.openai_key.unwrap().expose(), "dummy-destination-key");

    ok(&b, &["import-all", out.to_str().unwrap()]);
    assert_eq!(store.list().unwrap().len(), 1);

    store.resume(s.id()).unwrap().rename("Local change").unwrap();
    ok(&b, &["import-all", out.to_str().unwrap()]);
    assert_eq!(store.list().unwrap().len(), 2);
    assert_eq!(store.resume(s.id()).unwrap().summary().title, "Local change");

    ok(&b, &["import-all", out.to_str().unwrap(), "--overwrite"]);
    assert_eq!(store.resume(s.id()).unwrap().entries(), s.entries());

    let mut invalid: Value = serde_json::from_str(&text).unwrap();
    invalid["templates"][0]["name"] = json!("../bad");
    let bad = t.p("bad-all.json");
    fs::write(&bad, serde_json::to_vec(&invalid).unwrap()).unwrap();
    assert!(bundle::import_all(&b, &bcfg, &bad, true).is_err());
    assert_eq!(store.list().unwrap().len(), 2);
}

#[test]
fn completions_are_generated_for_all_shells() {
    let t = Temp::new();
    let a = t.ws("a");
    for shell in ["powershell", "bash", "zsh", "fish"] {
        let script = ok(&a, &["completions", shell]);
        for command in ["sessions", "templates", "export-all", "import-all", "undo", "--include-secrets"] {
            assert!(script.contains(command), "{} completion missing {}", shell, command);
        }
    }
    fails(&a, &["completions", "unknown"]);
    let help = ok(&a, &["--help"]);
    assert!(help.contains("export-all"));
    assert!(ok(&a, &["sessions", "--help"]).contains("rename"));
}

#[test]
fn slash_commands_parse_correctly() {
    assert_eq!(parse_command("/help").unwrap(), UiCommand::Help);
    assert_eq!(
        parse_command(r#"/save "C:\My Files\session.json""#).unwrap(),
        UiCommand::Portable(PortableSlash::Save(Some(PathBuf::from(r"C:\My Files\session.json"))))
    );
    assert_eq!(
        parse_command("/export md notes.md").unwrap(),
        UiCommand::Portable(PortableSlash::Export {
            format: Some(ExportFormat::Markdown),
            path: Some(PathBuf::from("notes.md")),
        })
    );
    assert_eq!(
        parse_command("/export json").unwrap(),
        UiCommand::Portable(PortableSlash::Export { format: Some(ExportFormat::Json), path: None })
    );
    assert_eq!(
        parse_command("/import saved.json").unwrap(),
        UiCommand::Portable(PortableSlash::Import(PathBuf::from("saved.json")))
    );
    assert_eq!(parse_command("/clear").unwrap(), UiCommand::Portable(PortableSlash::Clear));
    assert_eq!(parse_command("/model other").unwrap(), UiCommand::Model(Some("other".into())));
    assert_eq!(
        parse_command("/provider anthropic").unwrap(),
        UiCommand::Portable(PortableSlash::Provider(Some("anthropic".into())))
    );
    assert_eq!(
        parse_command("/undo list").unwrap(),
        UiCommand::Portable(PortableSlash::Undo { action: Some("list".into()), force: false })
    );
    assert_eq!(
        parse_command("/templates").unwrap(),
        UiCommand::Portable(PortableSlash::Templates(String::new()))
    );
    assert_eq!(
        parse_command("/search two words").unwrap(),
        UiCommand::Portable(PortableSlash::Search("two words".into()))
    );
    assert_eq!(parse_command("/status").unwrap(), UiCommand::Portable(PortableSlash::Status));
    for bad in ["/import", "/search", "/clear now", "/provider unknown", "/save \"unterminated", "/undo a b"] {
        assert!(parse_command(bad).is_err(), "{}", bad);
    }
}

struct Mock;
#[async_trait::async_trait]
impl AiProvider for Mock {
    fn name(&self) -> &str {
        "mock"
    }
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, ProviderError> {
        Ok(CompletionResponse {
            model: req.model.clone(),
            content: format!("mock reply: {}", req.messages.last().unwrap().content),
            tool_calls: vec![],
            usage: Default::default(),
            latency_ms: 0,
            finish_reason: None,
        })
    }
    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        Ok(vec![])
    }
}

fn repl(ws: &Path, config: AppConfig) -> Repl {
    let store = SessionStore::for_workspace(ws).unwrap();
    let mut session = store.create("Interactive", &config.local.model).unwrap();
    session.set_active_provider("local");
    Repl::new(
        ws,
        config,
        session,
        Arc::new(McpRegistry::new()),
        Box::new(|_| Arc::new(Mock) as Arc<dyn AiProvider>),
        true,
        false,
        false,
    ).unwrap()
}

async fn slash(r: &mut Repl, line: &str) -> String {
    r.handle_line(line).await.unwrap_or_else(|e| panic!("{}: {:#}", line, e)).1
}

#[test]
fn cli_status_shows_trial_and_starter_pack_without_curated_key() {
    let t = Temp::new();
    let a = t.ws("a");
    let path = a.join(".veritas/config.toml");
    settings::save(&path, &AppConfig::default()).unwrap();

    let status: Value = serde_json::from_str(&ok(&a, &["status"])).unwrap();
    let offer = status["starter_pack"]["description"].as_str().unwrap();
    assert!(offer.contains("Veritas IDE is free and open-source."));
    assert!(offer.contains("7-day free trial with 100 free Curated Knowledge Pack API calls"));
    assert!(offer.contains("before buying the $10 one-time Starter Pack"));
    assert!(offer.contains("After the trial, the $10 one-time Starter Pack includes $5 of Curated Knowledge Pack API credit"));
    assert!(offer.contains("1,000 pulls, or 2,000 pulls when opt-in Data Sharing is ON"));
    assert_eq!(status["starter_pack"]["trial_days"], 7);
    assert_eq!(status["starter_pack"]["trial_free_calls"], 100);
    assert_eq!(status["starter_pack"]["purchase_url"], veritas_ide::feedback::STARTER_PACK_URL);

    settings::save(&path, &secret_config()).unwrap();
    let connected: Value = serde_json::from_str(&ok(&a, &["status"])).unwrap();
    assert!(connected.get("starter_pack").is_none());
}

#[tokio::test]
async fn interactive_status_shows_trial_and_starter_pack_without_curated_key() {
    let t = Temp::new();
    let a = t.ws("a");
    let mut r = repl(&a, AppConfig::default());
    let status = slash(&mut r, "/status").await;
    assert!(status.contains("Veritas IDE is free and open-source."));
    assert!(status.contains("7-day free trial with 100 free Curated Knowledge Pack API calls"));
    assert!(status.contains("After the trial, the $10 one-time Starter Pack includes $5 of Curated Knowledge Pack API credit"));
    assert!(status.contains("1,000 pulls, or 2,000 pulls when opt-in Data Sharing is ON"));
    assert!(status.contains(veritas_ide::feedback::STARTER_PACK_URL));

    let mut connected = repl(&a, secret_config());
    let hidden = slash(&mut connected, "/status").await;
    assert!(!hidden.contains(veritas_ide::feedback::STARTER_PACK_URL));
}

#[tokio::test]
async fn slash_commands_execute_in_interactive_session() {
    let t = Temp::new();
    let a = t.ws("a");
    let mut r = repl(&a, secret_config());
    let original = r.session().id();

    slash(&mut r, "hello searchable world").await;
    let saved = t.p("chat.json");
    let md = t.p("chat.md");
    slash(&mut r, &format!("/save {}", saved.display())).await;
    slash(&mut r, &format!("/export md {}", md.display())).await;
    assert_eq!(portable::read_session(&saved).unwrap(), r.session().entries());
    assert!(fs::read_to_string(md).unwrap().contains("mock reply"));

    let help = slash(&mut r, "/help").await;
    for command in ["/save", "/export", "/import", "/undo", "/provider", "Ctrl+S"] {
        assert!(help.contains(command));
    }
    assert!(slash(&mut r, "/search searchable").await.contains(&original.to_string()));

    slash(&mut r, "/apply file.txt first").await;
    slash(&mut r, "/apply file.txt second").await;
    assert!(slash(&mut r, "/undo list").await.contains("file.txt"));
    slash(&mut r, "/undo").await;
    assert_eq!(fs::read_to_string(a.join("file.txt")).unwrap(), "first");

    slash(&mut r, "/templates save greet Say hello to {{name}}").await;
    assert!(slash(&mut r, "/templates").await.contains("greet"));
    assert!(slash(&mut r, "/templates use greet name=Shawn").await.contains("Say hello to Shawn"));

    assert!(slash(&mut r, "/provider openai").await.contains("openai"));
    assert_eq!(slash(&mut r, "/model custom-cloud").await, "Model: custom-cloud");
    assert!(slash(&mut r, "/status").await.contains("Provider: openai"));
    slash(&mut r, "/provider local").await;

    slash(&mut r, "/clear").await;
    assert_ne!(r.session().id(), original);
    assert!(r.session().messages().is_empty());
    assert!(!SessionStore::for_workspace(&a).unwrap().resume(original).unwrap().messages().is_empty());

    slash(&mut r, &format!("/import {}", saved.display())).await;
    assert_ne!(r.session().id(), original);
    assert_eq!(r.session().messages().len(), 2);

    let full = t.p("full.json");
    slash(&mut r, &format!("/backup {}", full.display())).await;
    assert!(!fs::read_to_string(&full).unwrap().contains("dummy-"));
    slash(&mut r, &format!("/restore {}", full.display())).await;

    let status = slash(&mut r, "/status").await;
    assert!(status.contains("Model:"));
    assert!(!status.contains("dummy-"));
    slash(&mut r, "/rename Interactive renamed").await;
    assert!(r.status_bar().contains("Interactive renamed"));
}

#[tokio::test]
async fn provider_switch_requires_credentials_and_shortcut_defaults_work() {
    let t = Temp::new();
    let a = t.ws("a");
    let mut r = repl(&a, AppConfig::default());
    assert!(r.handle_line("/provider gemini").await.is_err());
    assert_eq!(slash(&mut r, "/provider").await, "Provider: local");

    slash(&mut r, "/save").await;
    slash(&mut r, "/export").await;
    let id = r.session().id();
    assert!(a.join(format!(".veritas/exports/{}.json", id)).exists());
    assert!(a.join(format!(".veritas/exports/{}.md", id)).exists());
}

#[test]
fn piped_repl_supports_new_commands() {
    let t = Temp::new();
    let a = t.ws("a");
    let mut c = Command::new(env!("CARGO_BIN_EXE_veritas-ide"));
    c.arg("repl").current_dir(&a)
        .env_remove("VERITAS_CONFIG")
        .env_remove("VERITAS_SESSION")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().unwrap();
    child.stdin.take().unwrap()
        .write_all(b"/save chat.json\n/export md chat.md\n/status\n/quit\n").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Provider: local"));
    assert!(!stdout.contains("Error:"), "{}", stdout);
    assert!(a.join("chat.json").exists());
    assert!(a.join("chat.md").exists());
}
