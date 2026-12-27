use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use veritas_ide::config::AppConfig;
use veritas_ide::mcp::McpRegistry;
use veritas_ide::mcp_presets::{update_file, MCP_PRESETS};
use veritas_ide::settings;

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("veritas_mcp_presets_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(p.join("ws")).unwrap();
        Self(p)
    }
    fn ws(&self) -> PathBuf { self.0.join("ws") }
    fn local(&self) -> PathBuf { self.ws().join(".veritas").join("config.toml") }
    fn global(&self) -> PathBuf { self.0.join("global").join("config.toml") }
    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_veritas-ide"));
        c.arg("--workspace").arg(self.ws()).args(args).current_dir(self.ws());
        c.env("VERITAS_GLOBAL_CONFIG", self.global());
        for name in ["VERITAS_CONFIG", "VERITAS_MCP_COMMAND", "VERITAS_MCP_ARGS", "LOCAL_TIMEOUT_SECS"] {
            c.env_remove(name);
        }
        c
    }
    fn run(&self, args: &[&str]) -> Output { self.command(args).output().unwrap() }
    fn ok(&self, args: &[&str]) -> String {
        let o = self.run(args);
        assert!(o.status.success(), "{:?} failed: {}", args, String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap()
    }
    fn json(&self, args: &[&str]) -> Value { serde_json::from_str(&self.ok(args)).unwrap() }
    fn write_local(&self, text: &str) {
        fs::create_dir_all(self.local().parent().unwrap()).unwrap();
        fs::write(self.local(), text).unwrap();
    }
}
impl Drop for Temp {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}

#[test]
fn mcp_presets_lists_rea_without_enabling_it() {
    let t = Temp::new();
    let out = t.ok(&["mcp", "presets"]);
    assert!(out.contains("rea: REA (Reverse Engineer Anything)"));
    assert!(out.contains("npx -y rea-agents@7.1.0 mcp"));
    assert!(out.contains("github.com/morluto/rea"));
    assert!(!t.local().exists());
    assert!(!t.global().exists());

    let example: Value = serde_json::from_str(include_str!("../mcp/rea-mcp.example.json")).unwrap();
    let preset = MCP_PRESETS.iter().find(|p| p.name == "rea").unwrap();
    assert_eq!(example["mcpServers"]["rea"]["command"], preset.command);
    assert_eq!(example["mcpServers"]["rea"]["args"], json!(preset.args));
}

#[test]
fn mcp_enable_disable_list_and_status() {
    let t = Temp::new();
    assert_eq!(t.json(&["mcp", "list"]), json!([]));
    t.ok(&["mcp", "disable", "rea"]);
    assert!(!t.local().exists());

    t.ok(&["mcp", "enable", "rea"]);
    let cfg = settings::load_file(&t.local()).unwrap();
    assert_eq!(cfg.mcp_servers.len(), 1);
    let s = &cfg.mcp_servers[0];
    assert_eq!(s.name, "rea");
    assert_eq!(s.transport, "stdio");
    assert_eq!(s.command.as_deref(), Some("npx"));
    assert_eq!(s.args, vec!["-y", "rea-agents@7.1.0", "mcp"]);
    assert!(s.enabled);
    assert_eq!(t.json(&["mcp", "list"]), json!([
        {"name":"rea","transport":"stdio","enabled":true,"status":"enabled"}
    ]));
    let status = t.json(&["status"]);
    assert_eq!(status["configured_mcp_servers"], json!(["rea"]));
    assert_eq!(status["enabled_mcp_server_count"], 1);

    t.ok(&["mcp", "disable", "rea"]);
    assert_eq!(t.json(&["mcp", "list"]), json!([
        {"name":"rea","transport":"stdio","enabled":false,"status":"disabled"}
    ]));
    let status = t.json(&["status"]);
    assert_eq!(status["configured_mcp_servers"], json!([]));
    assert_eq!(status["enabled_mcp_server_count"], 0);
    assert_eq!(status["disabled_mcp_servers"], json!(["rea"]));
    assert_eq!(t.json(&["mcp", "tools"]), json!([]));

    t.ok(&["mcp", "disable", "rea"]);
    t.ok(&["mcp", "enable", "rea"]);
    let cfg = settings::load_file(&t.local()).unwrap();
    assert_eq!(cfg.mcp_servers.len(), 1);
    assert!(cfg.mcp_servers[0].enabled);
}

#[test]
fn repeated_enable_preserves_other_settings_and_secrets() {
    let t = Temp::new();
    let original = r#"# Keep this comment
[local]
model = "custom-model"
timeout_secs = 90

[frontier]
openai_key = "dummy-test-secret"

[privacy]
data_sharing = false

[[mcp_servers]]
name = "other"
transport = "stdio"
command = "other-server"
args = ["--api-key", "dummy-mcp-secret"]
"#;
    t.write_local(original);
    let before: toml::Value = toml::from_str(original).unwrap();
    let out = t.ok(&["mcp", "enable", "rea"]);
    assert!(!out.contains("dummy-test-secret"));
    let first = fs::read_to_string(t.local()).unwrap();
    assert!(first.starts_with(original));
    t.ok(&["mcp", "enable", "rea"]);
    assert_eq!(fs::read_to_string(t.local()).unwrap(), first);

    let after: toml::Value = toml::from_str(&first).unwrap();
    for section in ["local", "frontier", "privacy"] {
        assert_eq!(before[section], after[section]);
    }
    assert_eq!(before["mcp_servers"][0], after["mcp_servers"][0]);
    assert_eq!(after["mcp_servers"].as_array().unwrap().len(), 2);

    let listed = t.ok(&["mcp", "list"]);
    assert!(!listed.contains("dummy-mcp-secret"));
    assert!(!listed.contains("dummy-test-secret"));

    t.ok(&["mcp", "disable", "rea"]);
    let disabled: toml::Value = toml::from_str(&fs::read_to_string(t.local()).unwrap()).unwrap();
    for section in ["local", "frontier", "privacy"] {
        assert_eq!(before[section], disabled[section]);
    }
    assert_eq!(before["mcp_servers"][0], disabled["mcp_servers"][0]);
}

#[test]
fn global_mcp_commands_and_workspace_inheritance() {
    let t = Temp::new();
    t.ok(&["mcp", "enable", "rea", "--global"]);
    assert!(t.global().exists());
    assert!(!t.local().exists());
    assert_eq!(t.json(&["mcp", "list", "--global"])[0]["enabled"], true);
    assert_eq!(t.json(&["mcp", "list"])[0]["name"], "rea");

    // The first workspace change inherits the global configuration.
    t.ok(&["mcp", "disable", "rea"]);
    assert_eq!(t.json(&["mcp", "list"])[0]["enabled"], false);
    assert_eq!(t.json(&["mcp", "list", "--global"])[0]["enabled"], true);

    let out = t.ok(&["mcp", "disable", "rea", "--global"]);
    assert!(out.contains("takes precedence"));
    assert_eq!(t.json(&["mcp", "list", "--global"])[0]["enabled"], false);
}

#[test]
fn mcp_config_round_trip_and_legacy_default() {
    let t = Temp::new();
    t.write_local("mcp_servers = []

[local]
timeout_secs = 75
");
    update_file(&t.local(), None, "rea", true).unwrap();
    update_file(&t.local(), None, "rea", false).unwrap();

    let cfg = settings::load_file(&t.local()).unwrap();
    assert!(!cfg.mcp_servers[0].enabled);
    let text = settings::render(settings::to_value(&cfg, true).unwrap(), false).unwrap();
    assert!(!AppConfig::from_toml_str(&text).unwrap().mcp_servers[0].enabled);

    settings::save(&t.local(), &cfg).unwrap();
    let saved = settings::load_file(&t.local()).unwrap();
    assert!(!saved.mcp_servers[0].enabled);
    assert_eq!(saved.local.timeout_secs, 75);

    t.ok(&["config", "set", "mcp_servers.0.enabled", "true"]);
    assert!(settings::load_file(&t.local()).unwrap().mcp_servers[0].enabled);

    let legacy = AppConfig::from_toml_str(
        r#"[[mcp_servers]]
name = "legacy"
transport = "stdio"
command = "legacy"
args = []
"#,
    ).unwrap();
    assert!(legacy.mcp_servers[0].enabled);
}

#[test]
fn mcp_explicit_json_config_and_duplicate_entries() {
    let t = Temp::new();
    let path = t.0.join("custom.json");
    let entry = json!({"name":"rea","transport":"stdio","command":"npx","args":["-y","rea-agents@7.1.0","mcp"]});
    fs::write(&path, json!({"mcp_servers":[entry.clone(), entry],"local":{"timeout_secs":80}}).to_string()).unwrap();

    let o = t.command(&["mcp", "disable", "rea"]).env("VERITAS_CONFIG", &path).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let cfg = settings::load_file(&path).unwrap();
    assert_eq!(cfg.mcp_servers.len(), 1);
    assert!(!cfg.mcp_servers[0].enabled);
    assert_eq!(cfg.local.timeout_secs, 80);

    let o = t.command(&["mcp", "enable", "rea"]).env("VERITAS_CONFIG", &path).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(settings::load_file(&path).unwrap().mcp_servers[0].enabled);
    assert!(!t.local().exists());
}

#[test]
fn invalid_mcp_changes_leave_configuration_untouched() {
    let t = Temp::new();
    let original = "[local]
timeout_secs = 60
";
    t.write_local(original);
    for action in ["enable", "disable"] {
        let o = t.run(&["mcp", action, "unknown"]);
        assert!(!o.status.success());
        assert!(String::from_utf8_lossy(&o.stderr).contains("Unknown MCP server or preset"));
    }
    let o = t.run(&["mcp", "enable"]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("required arguments"));
    assert_eq!(fs::read_to_string(t.local()).unwrap(), original);

    let invalid = r#"[frontier]
openai_key = "dummy-secret"
invalid = [
"#;
    t.write_local(invalid);
    let o = t.run(&["mcp", "enable", "rea"]);
    assert!(!o.status.success());
    assert!(!String::from_utf8_lossy(&o.stderr).contains("dummy-secret"));
    assert_eq!(fs::read_to_string(t.local()).unwrap(), invalid);
}

#[tokio::test]
async fn disabled_mcp_server_is_not_started() {
    let registry = McpRegistry::new();
    let mut server = MCP_PRESETS[0].config();
    server.enabled = false;
    server.command = Some("veritas-nonexistent-mcp-command".into());
    registry.connect_config(&server).await.unwrap();
    assert!(registry.server_names().await.is_empty());
    server.enabled = true;
    assert!(registry.connect_config(&server).await.is_err());
}
