use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use serde_json::Value;
use veritas_ide::settings;

struct Fixture {
    dir: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("veritas_timeout_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join("workspace")).unwrap();
        Self { dir }
    }
    fn ws(&self) -> PathBuf { self.dir.join("workspace") }
    fn global(&self) -> PathBuf { self.dir.join("global.toml") }
    fn local(&self) -> PathBuf { self.ws().join(".veritas/config.toml") }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_veritas-ide"));
        c.arg("--workspace").arg(self.ws()).args(args).current_dir(self.ws());
        c.env("VERITAS_GLOBAL_CONFIG", self.global());
        for name in [
            "VERITAS_CONFIG", "VERITAS_SESSION", "LOCAL_BASE_URL", "LOCAL_MODEL",
            "LOCAL_TIMEOUT_SECS", "FRONTIER_DEFAULT_PROVIDER", "CURATED_API_KEY",
            "OPENAI_API_KEY", "ANTHROPIC_API_KEY", "XAI_API_KEY", "GEMINI_API_KEY", "GOOGLE_API_KEY",
        ] {
            c.env_remove(name);
        }
        for (name, value) in env {
            c.env(name, value);
        }
        c.output().unwrap()
    }

    fn ok(&self, args: &[&str], env: &[(&str, &str)]) -> String {
        let o = self.run(args, env);
        assert!(o.status.success(), "{:?}: {}", args, String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap()
    }

    fn status(&self, env: &[(&str, &str)]) -> u64 {
        let status: Value = serde_json::from_str(&self.ok(&["status"], env)).unwrap();
        status["local_timeout_secs"].as_u64().unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn default_timeout_is_sixty_seconds() {
    let f = Fixture::new();
    assert_eq!(f.ok(&["config", "get", "local.timeout_secs"], &[]).trim(), "300");
    assert_eq!(f.status(&[]), 300);
    let setup = f.ok(&["setup", "--defaults", "--skip-probe"], &[]);
    assert!(setup.contains("Local model timeout : 300 seconds (default: 300 seconds)"), "{setup}");
    assert!(setup.contains("veritas-ide config set local.timeout_secs"));
}

#[test]
fn config_set_persists_timeout_and_rejects_invalid_values() {
    let f = Fixture::new();
    f.ok(&["config", "set", "local.timeout_secs", "300"], &[]);
    assert_eq!(f.ok(&["config", "get", "local.timeout_secs"], &[]).trim(), "300");
    assert_eq!(settings::load_file(&f.local()).unwrap().local.timeout_secs, 300);
    assert_eq!(f.status(&[]), 300);
    let before = fs::read(f.local()).unwrap();
    for invalid in ["0", "-1", "abc", "2.5", ""] {
        assert!(!f.run(&["config", "set", "local.timeout_secs", invalid], &[]).status.success(), "{invalid}");
        assert_eq!(fs::read(f.local()).unwrap(), before);
    }
    let fresh = Fixture::new();
    assert!(!fresh.run(&["config", "set", "local.timeout_secs", "0"], &[]).status.success());
    assert!(!fresh.local().exists());
}

#[test]
fn toml_and_environment_timeout_precedence() {
    let f = Fixture::new();
    fs::write(f.global(), "[local]\nmodel = \"global-model\"\ntimeout_secs = 180\n").unwrap();
    assert_eq!(f.ok(&["config", "get", "local.timeout_secs"], &[]).trim(), "180");
    assert_eq!(f.status(&[]), 180);
    assert_eq!(f.status(&[("LOCAL_TIMEOUT_SECS", "90")]), 90);

    fs::create_dir_all(f.local().parent().unwrap()).unwrap();
    fs::write(f.local(), "[local]\ntimeout_secs = 240\n").unwrap();
    assert_eq!(f.status(&[]), 240);
    assert_eq!(f.status(&[("LOCAL_TIMEOUT_SECS", "30")]), 30);
    assert_eq!(f.status(&[("LOCAL_TIMEOUT_SECS", "0")]), 240);
    assert_eq!(f.status(&[("LOCAL_TIMEOUT_SECS", "invalid")]), 240);

    let explicit = f.dir.join("explicit.toml");
    fs::write(&explicit, "[local]\ntimeout_secs = 400\n").unwrap();
    let explicit = explicit.to_str().unwrap();
    assert_eq!(f.status(&[("VERITAS_CONFIG", explicit)]), 400);
    assert_eq!(f.status(&[("VERITAS_CONFIG", explicit), ("LOCAL_TIMEOUT_SECS", "20")]), 20);

    // Changing another setting while an environment override is active must not persist the override.
    f.ok(&["config", "set", "local.model", "other-model"], &[("LOCAL_TIMEOUT_SECS", "30")]);
    assert_eq!(settings::load_file(&f.local()).unwrap().local.timeout_secs, 240);

    fs::write(f.local(), "[local]\ntimeout_secs = 0\n").unwrap();
    assert!(!f.run(&["status"], &[]).status.success());
}

#[test]
fn first_workspace_timeout_change_preserves_global_settings() {
    let f = Fixture::new();
    fs::write(f.global(), "[local]\nmodel = \"global-model\"\ntimeout_secs = 180\n").unwrap();
    f.ok(&["config", "set", "local.timeout_secs", "90"], &[("LOCAL_TIMEOUT_SECS", "30")]);
    let local = settings::load_file(&f.local()).unwrap();
    assert_eq!(local.local.model, "global-model");
    assert_eq!(local.local.timeout_secs, 90);
    assert_eq!(settings::load_file(&f.global()).unwrap().local.timeout_secs, 180);
}
