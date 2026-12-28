//! Opt-in, anonymous outcome feedback. Only fixed, generic values leave the machine.
use crate::config::AppConfig;
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const STARTER_PACK_URL: &str = "https://buy.stripe.com/dRm6oGdfwbuncLW4PcbMQ00";
const TIMEOUT: Duration = Duration::from_secs(2);
const MAX_PENDING: usize = 8;

pub fn has_curated_key(cfg: &AppConfig) -> bool {
    cfg.curated_api
        .resolve_api_key()
        .as_ref()
        .map(|k| {
            let k = k.expose().trim();
            !k.is_empty() && k != "[REDACTED]"
        })
        .unwrap_or(false)
}

pub fn starter_pack_notice(cfg: &AppConfig) -> Option<String> {
    if has_curated_key(cfg) {
        None
    } else {
        Some(format!(
            "Veritas IDE is free and open-source.\n  Start with a 7-day free trial with 100 free Curated Knowledge Pack API calls\n  before buying the $10 one-time Starter Pack.\n  After the trial, the $10 one-time Starter Pack includes $5 of Curated Knowledge Pack API credit\n  (1,000 pulls, or 2,000 pulls when opt-in Data Sharing is ON).\n  Buy: {}",
            STARTER_PACK_URL
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FeedbackPayload {
    pub outcome: &'static str,
    pub reason: &'static str,
    pub language: &'static str,
    pub version: &'static str,
}

/// Classify arbitrary local text into a fixed category. No input text is ever returned.
pub fn sanitize_reason(success: bool, raw: &str) -> &'static str {
    if success {
        return "completed";
    }
    let lower = raw.to_ascii_lowercase();
    const CATEGORIES: &[(&str, &[&str])] = &[
        ("model_error", &["truncated", "token limit", "unclosed markdown", "unbalanced braces", "leaked control token", "unterminated string"]),
        ("timeout", &["timed out", "timeout", "time out"]),
        ("turn_limit", &["turn_limit", "maximum turns", "max turns"]),
        ("permission_denied", &["permission denied", "access is denied", "access denied", "permission_denied"]),
        ("dependency_error", &["could not find crate", "failed to resolve", "modulenotfounderror", "no module named", "cannot find module", "dependency_error", "missing dependency"]),
        ("test_failure", &["test failed", "tests failed", "test_failure", "assertionerror", "assertion failed", "failures:", "failed tests"]),
        ("syntax_error", &["syntaxerror", "syntax error", "syntax_error", "unexpected token", "unexpected eof"]),
        ("type_error", &["typeerror", "type error", "type_error", "mismatched types", "cannot find type"]),
        ("compile_error", &["compile", "compilation", "could not compile", "compiler", "borrow", "error[e"]),
        ("file_not_found", &["no such file", "file not found", "filenotfounderror", "file_not_found", "cannot find the path", "cannot find the file"]),
        ("command_not_found", &["command not found", "command_not_found", "is not recognized as"]),
        ("network_error", &["connection refused", "connection reset", "network_error", "error sending request", "failed to connect"]),
        ("model_error", &["model_error", "ai provider", "provider error", "empty response"]),
    ];
    for (category, needles) in CATEGORIES {
        if lower == *category || needles.iter().any(|n| lower.contains(n)) {
            return category;
        }
    }
    "unspecified_failure"
}

fn language_from_hint(hint: &str) -> Option<&'static str> {
    for token in hint.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | '(' | ')' | '=') || c == '\u{60}') {
        let token = token.trim_matches(|c: char| matches!(c, ':' | '.' | '!' | '?' | '[' | ']')).to_ascii_lowercase();
        if token.is_empty() {
            continue;
        }
        let base = token.rsplit(['/', '\\']).next().unwrap_or(&token);
        let base = base.split(':').next().unwrap_or(base);
        if let Some((_, ext)) = base.rsplit_once('.') {
            let lang = match ext {
                "rs" => Some("rust"),
                "py" | "pyw" => Some("python"),
                "go" => Some("go"),
                "js" | "jsx" | "mjs" | "cjs" => Some("javascript"),
                "ts" | "tsx" => Some("typescript"),
                "java" => Some("java"),
                "cs" => Some("csharp"),
                "cpp" | "cc" | "cxx" => Some("cpp"),
                "c" | "h" => Some("c"),
                "rb" => Some("ruby"),
                "ps1" => Some("powershell"),
                "sh" => Some("shell"),
                "sql" => Some("sql"),
                _ => None,
            };
            if lang.is_some() {
                return lang;
            }
        }
        let lang = match base {
            "cargo" | "cargo.exe" | "rustc" | "rust" => Some("rust"),
            "python" | "python3" | "python.exe" | "py" | "pytest" | "pip" => Some("python"),
            "golang" => Some("go"),
            "javascript" | "node" | "node.exe" | "npm" | "npx" => Some("javascript"),
            "typescript" | "tsc" => Some("typescript"),
            "java" | "javac" => Some("java"),
            "csharp" | "c#" | "dotnet" => Some("csharp"),
            "cpp" | "c++" | "g++" => Some("cpp"),
            "gcc" => Some("c"),
            "ruby" => Some("ruby"),
            "powershell" | "pwsh" => Some("powershell"),
            "bash" => Some("shell"),
            "sql" => Some("sql"),
            _ => None,
        };
        if lang.is_some() {
            return lang;
        }
    }
    let words: Vec<String> = hint
        .split_whitespace()
        .take(2)
        .map(|w| w.to_ascii_lowercase())
        .collect();
    if words.first().map(String::as_str) == Some("go")
        && words.get(1).map(|w| matches!(w.as_str(), "build" | "test" | "run" | "vet" | "fmt" | "mod" | "get")).unwrap_or(false)
    {
        return Some("go");
    }
    None
}

fn normalize_language(language: &str) -> &'static str {
    const ALLOWED: &[&str] = &[
        "rust", "python", "go", "javascript", "typescript", "java", "csharp", "cpp", "c",
        "ruby", "powershell", "shell", "sql",
    ];
    ALLOWED.iter().copied().find(|l| *l == language).unwrap_or("unknown")
}

/// Determine a generic language from the target file's extension first.
pub fn file_language(root: &Path, file: &str) -> &'static str {
    let base = file.rsplit(['/', '\\']).next().unwrap_or(file);
    if let Some((_, ext)) = base.rsplit_once('.') {
        let ext = ext.to_ascii_lowercase();
        let probe = format!("file.{}", ext);
        if let Some(lang) = language_from_hint(&probe) {
            return lang;
        }
    }
    detect_language(root, file)
}

/// Determine only a generic language, locally.
pub fn detect_language(root: &Path, hint: &str) -> &'static str {
    if let Some(lang) = language_from_hint(hint) {
        return lang;
    }
    let mut found: Vec<&'static str> = Vec::new();
    for (files, lang) in [
        (&["Cargo.toml"][..], "rust"),
        (&["go.mod"][..], "go"),
        (&["pyproject.toml", "requirements.txt", "setup.py", "Pipfile"][..], "python"),
        (&["tsconfig.json"][..], "typescript"),
        (&["package.json"][..], "javascript"),
        (&["pom.xml", "build.gradle"][..], "java"),
    ] {
        if files.iter().any(|f| root.join(f).is_file()) {
            if lang == "javascript" && found.contains(&"typescript") {
                continue;
            }
            found.push(lang);
        }
    }
    if found.len() == 1 { found[0] } else { "unknown" }
}

#[derive(Debug, Clone)]
pub struct PreparedFeedback {
    endpoint: String,
    payload: FeedbackPayload,
}

impl PreparedFeedback {
    pub fn payload(&self) -> &FeedbackPayload {
        &self.payload
    }
}

/// The single gate for constructing feedback. Returns None before inspecting any
/// outcome details when Data Sharing is OFF or no Curated API is enabled.
pub fn prepare(
    cfg: &AppConfig,
    success: bool,
    details: impl FnOnce() -> (String, &'static str),
) -> Option<PreparedFeedback> {
    if !cfg.privacy.data_sharing || !cfg.curated_api.enabled {
        return None;
    }
    let base = cfg.curated_api.base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return None;
    }
    let parsed = reqwest::Url::parse(base).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    let (reason, language) = details();
    Some(PreparedFeedback {
        endpoint: format!("{}/v1/feedback", base),
        payload: FeedbackPayload {
            outcome: if success { "success" } else { "failure" },
            reason: sanitize_reason(success, &reason),
            language: normalize_language(language),
            version: env!("CARGO_PKG_VERSION"),
        },
    })
}

fn pending() -> &'static Mutex<Vec<JoinHandle<()>>> {
    static PENDING: OnceLock<Mutex<Vec<JoinHandle<()>>>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(Vec::new()))
}

fn revocations() -> &'static Mutex<HashMap<PathBuf, u64>> {
    static REVOKED: OnceLock<Mutex<HashMap<PathBuf, u64>>> = OnceLock::new();
    REVOKED.get_or_init(|| Mutex::new(HashMap::new()))
}

fn revocation_count(root: &Path) -> u64 {
    revocations()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(root)
        .copied()
        .unwrap_or(0)
}

/// Cancel feedback that has not yet been sent for this workspace.
pub fn cancel_pending(root: &Path) {
    let mut map = revocations().lock().unwrap_or_else(|e| e.into_inner());
    *map.entry(root.to_path_buf()).or_insert(0) += 1;
}

fn saved_config_path(root: &Path) -> Option<PathBuf> {
    let explicit = std::env::var_os("VERITAS_CONFIG").filter(|v| !v.to_string_lossy().trim().is_empty());
    if let Some(p) = explicit {
        return Some(PathBuf::from(p));
    }
    if root.exists() {
        if let Ok(p) = crate::settings::config_path(root) {
            if p.exists() {
                return Some(p);
            }
        }
    }
    crate::settings::global_config_path().filter(|p| p.exists())
}

async fn post(prepared: &PreparedFeedback) {
    let Ok(url) = reqwest::Url::parse(&prepared.endpoint) else { return };
    let mut builder = reqwest::Client::builder()
        .timeout(TIMEOUT)
        .connect_timeout(TIMEOUT)
        .redirect(reqwest::redirect::Policy::none());
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]" | "::1"));
    if loopback {
        builder = builder.no_proxy();
    }
    if let Ok(client) = builder.build() {
        // Anonymous by design: no API key, cookies, or identifying headers.
        let _ = client.post(url).json(&prepared.payload).send().await;
    }
}

/// Queue best-effort feedback on a background thread. Returns whether it was queued.
pub fn send(
    root: &Path,
    cfg: &AppConfig,
    success: bool,
    details: impl FnOnce() -> (String, &'static str),
) -> bool {
    if !cfg.privacy.data_sharing {
        return false;
    }
    let Some(prepared) = prepare(cfg, success, details) else {
        return false;
    };
    let mut threads = pending().lock().unwrap_or_else(|e| e.into_inner());
    threads.retain(|t| !t.is_finished());
    if threads.len() >= MAX_PENDING {
        return false;
    }
    let root = root.to_path_buf();
    let generation = revocation_count(&root);
    let saved = saved_config_path(&root);
    let base = cfg.curated_api.base_url.clone();
    let handle = std::thread::Builder::new()
        .name("veritas-feedback".into())
        .spawn(move || {
            if revocation_count(&root) != generation {
                return;
            }
            if let Some(path) = saved {
                match crate::settings::load_file(&path) {
                    Ok(current)
                        if current.privacy.data_sharing
                            && current.curated_api.enabled
                            && current.curated_api.base_url == base => {}
                    _ => return,
                }
            }
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
                rt.block_on(async {
                    let _ = tokio::time::timeout(TIMEOUT, post(&prepared)).await;
                });
                rt.shutdown_background();
            }
        });
    match handle {
        Ok(h) => {
            threads.push(h);
            true
        }
        Err(_) => false,
    }
}

/// Give queued feedback a brief chance to finish before the process exits.
/// Called only after the command's output has been delivered.
pub fn flush() {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let done = {
            let mut threads = pending().lock().unwrap_or_else(|e| e.into_inner());
            threads.retain(|t| !t.is_finished());
            threads.is_empty()
        };
        if done || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Record a generic local lesson and queue the anonymous outcome signal.
pub fn report(
    root: &Path,
    cfg: &AppConfig,
    success: bool,
    reason: &str,
    language_hint: &str,
    record_local: bool,
) {
    if !cfg.privacy.data_sharing {
        return;
    }
    let generic = sanitize_reason(success, reason);
    if record_local {
        let _ = crate::ci_arch::record_metacognition_outcome(root, success, generic);
    }
    let _ = send(root, cfg, success, || {
        (generic.to_string(), detect_language(root, language_hint))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("veritas_feedback_{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn config(url: String, sharing: bool) -> AppConfig {
        let mut cfg = AppConfig::default();
        cfg.privacy.data_sharing = sharing;
        cfg.curated_api.enabled = true;
        cfg.curated_api.base_url = url;
        cfg
    }

    #[test]
    fn sanitizer_reduces_private_details_to_generic_reason() {
        let raw = "C:\\Users\\Alice\\SecretProject\\src\\main.rs: Alice failed in SecretProject\nlet password = \"hunter2\";\n/home/alice/private.py prompt: build my secret app\nerror[E0308]: mismatched types";
        let reason = sanitize_reason(false, raw);
        assert_eq!(reason, "type_error");
        for private in ["Alice", "SecretProject", "main.rs", "hunter2", "/home", "secret app"] {
            assert!(!reason.contains(private));
        }
        assert_eq!(sanitize_reason(false, "Alice SecretProject /tmp/a.rs"), "unspecified_failure");
        assert_eq!(sanitize_reason(false, &"private ".repeat(10000)), "unspecified_failure");
        assert_eq!(sanitize_reason(true, raw), "completed");
        assert!(reason.len() < 32);
    }

    #[test]
    fn disabled_data_sharing_never_constructs_or_sends_feedback() {
        let dir = Temp::new();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let cfg = config(url, false);
        assert!(!AppConfig::default().privacy.data_sharing);
        assert!(prepare(&cfg, false, || panic!("disabled feedback must not inspect details")).is_none());
        assert!(!send(&dir.0, &cfg, false, || panic!("disabled feedback must not inspect details")));
        report(&dir.0, &cfg, false, "compile error", "cargo build", true);
        crate::ci_arch::record_run_outcome(&dir.0, &cfg, "cargo build", 1, "compile error").unwrap();
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        assert!(!dir.0.join(".veritas").exists());
    }

    #[test]
    fn payload_contains_only_four_allowed_keys() {
        let cfg = config("http://127.0.0.1:9/".into(), true);
        let p = prepare(&cfg, false, || ("Alice /home/alice/project syntax error".into(), "AliceProject".into())).unwrap();
        assert_eq!(p.endpoint, "http://127.0.0.1:9/v1/feedback");
        let v = serde_json::to_value(p.payload()).unwrap();
        let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, vec!["language", "outcome", "reason", "version"]);
        assert_eq!(v["outcome"], "failure");
        assert_eq!(v["reason"], "syntax_error");
        assert_eq!(v["language"], "unknown");
        assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));

        let mut disabled_api = cfg.clone();
        disabled_api.curated_api.enabled = false;
        assert!(prepare(&disabled_api, true, || panic!("unconfigured")).is_none());
        let mut empty = cfg;
        empty.curated_api.base_url = "  ".into();
        assert!(prepare(&empty, true, || panic!("unconfigured")).is_none());
    }

    #[test]
    fn opted_in_run_sends_anonymous_feedback_and_keeps_local_lessons() {
        let dir = Temp::new();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let mut cfg = config(url, true);
        cfg.curated_api.api_key = Some(crate::config::SecretString::new("dummy-private-key"));
        crate::settings::save(&dir.0.join(".veritas/config.toml"), &cfg).unwrap();
        crate::ci_arch::record_run_outcome(
            &dir.0,
            &cfg,
            "python C:\\Users\\Alice\\SecretProject\\app.py",
            1,
            "SyntaxError: invalid syntax",
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut stream = loop {
            match listener.accept() {
                Ok((s, _)) => break s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => panic!("feedback request missing: {}", e),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut data = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            let n = stream.read(&mut buf).unwrap();
            if n == 0 { break; }
            data.extend_from_slice(&buf[..n]);
            if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&data[..pos]).to_ascii_lowercase();
                let len: usize = headers
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                if data.len() >= pos + 4 + len { break; }
            }
        }
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        let text = String::from_utf8(data).unwrap();
        assert!(text.starts_with("POST /v1/feedback HTTP/1.1"));
        assert!(!text.to_ascii_lowercase().contains("authorization:"));
        for private in ["Alice", "SecretProject", "app.py", "dummy-private-key"] {
            assert!(!text.contains(private));
        }
        let body: serde_json::Value = serde_json::from_str(text.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(body, serde_json::json!({
            "outcome": "failure",
            "reason": "syntax_error",
            "language": "python",
            "version": env!("CARGO_PKG_VERSION")
        }));
        let local: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.0.join(".veritas/ci/metacognition.json")).unwrap(),
        ).unwrap();
        assert_eq!(local["lessons"].as_array().unwrap().len(), 1);
        assert_eq!(crate::ci_arch::load_lessons(&dir.0).unwrap().lessons.len(), 1);
    }

    #[test]
    fn repeated_runs_preserve_local_memory_and_last_run() {
        let dir = Temp::new();
        let mut cfg = AppConfig::default();
        cfg.privacy.data_sharing = true;
        for _ in 0..2 {
            crate::runner::run_workspace_command(&dir.0, "echo veritas").unwrap();
            crate::ci_arch::record_run_outcome(&dir.0, &cfg, "echo veritas", 0, "veritas").unwrap();
            crate::ci_arch::add_palace_entry(&dir.0, "Architecture", "Keep data local.", vec![], true).unwrap();
        }
        report(&dir.0, &cfg, true, "", "rust", true);
        assert_eq!(crate::ci_arch::load_lessons(&dir.0).unwrap().lessons.len(), 2);
        let meta: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.0.join(".veritas/ci/metacognition.json")).unwrap()
        ).unwrap();
        assert_eq!(meta["lessons"].as_array().unwrap().len(), 3);
        assert!(crate::runner::load_last_run(&dir.0).unwrap().is_some());
    }

    #[test]
    fn starter_pack_is_shown_only_without_curated_key() {
        let mut cfg = AppConfig::default();
        let notice = starter_pack_notice(&cfg).unwrap();
        assert!(notice.contains(STARTER_PACK_URL));
        for expected in [
            "Veritas IDE is free and open-source.",
            "7-day free trial with 100 free Curated Knowledge Pack API calls",
            "before buying the $10 one-time Starter Pack",
            "After the trial, the $10 one-time Starter Pack includes $5 of Curated Knowledge Pack API credit",
            "1,000 pulls, or 2,000 pulls when opt-in Data Sharing is ON",
        ] {
            assert!(notice.contains(expected), "missing offer text: {expected}");
        }
        cfg.curated_api.api_key = Some(crate::config::SecretString::new("dummy"));
        assert!(starter_pack_notice(&cfg).is_none());
        cfg.curated_api.api_key = Some(crate::config::SecretString::new(" "));
        assert!(starter_pack_notice(&cfg).is_some());
    }
}
