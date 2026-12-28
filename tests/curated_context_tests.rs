use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use veritas_ide::ci_arch::{self, CiOutcome, CuratedContext};
use veritas_ide::config::{AppConfig, SecretString};
use veritas_ide::settings;

#[derive(Clone)]
struct Request {
    path: String,
    auth: Option<String>,
    body: Value,
}

struct Server {
    url: String,
    requests: Arc<Mutex<Vec<Request>>>,
    connections: Arc<AtomicUsize>,
    content: Arc<Mutex<(String, String)>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let connections = Arc::new(AtomicUsize::new(0));
        let content = Arc::new(Mutex::new((String::new(), String::new())));
        let stop = Arc::new(AtomicBool::new(false));
        let (rq, cn, ct, st) = (requests.clone(), connections.clone(), content.clone(), stop.clone());
        let thread = thread::spawn(move || {
            while !st.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        cn.fetch_add(1, Ordering::SeqCst);
                        stream.set_nonblocking(false).unwrap();
                        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        let mut first = String::new();
                        let _ = reader.read_line(&mut first);
                        let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
                        let mut len = 0;
                        let mut auth = None;
                        loop {
                            let mut line = String::new();
                            if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
                                break;
                            }
                            if let Some((k, v)) = line.split_once(':') {
                                if k.eq_ignore_ascii_case("content-length") {
                                    len = v.trim().parse().unwrap_or(0);
                                } else if k.eq_ignore_ascii_case("authorization") {
                                    auth = Some(v.trim().to_string());
                                }
                            }
                        }
                        let mut data = vec![0; len];
                        let _ = reader.read_exact(&mut data);
                        let body: Value = serde_json::from_slice(&data).unwrap_or(Value::Null);
                        let response = if path == "/v1/query" {
                            let c = ct.lock().unwrap();
                            json!({"doc_context": c.0, "code_context": c.1})
                        } else if path.ends_with("/chat/completions") {
                            json!({"choices":[{"message":{"role":"assistant","content":"fn main() {}\n"},"finish_reason":"stop"}]})
                        } else {
                            json!({})
                        };
                        rq.lock().unwrap().push(Request { path, auth, body });
                        let response = response.to_string();
                        let _ = write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            response.len(),
                            response
                        );
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(3));
                    }
                    Err(_) => break,
                }
            }
        });
        Self { url, requests, connections, content, stop, thread: Some(thread) }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Fixture {
    dir: PathBuf,
    api: Server,
    model: Server,
}

impl Fixture {
    fn new(sharing: bool) -> Self {
        let dir = std::env::temp_dir().join(format!("veritas_curated_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join("workspace")).unwrap();
        fs::write(dir.join("workspace/main.rs"), "fn main() {}\n").unwrap();
        let f = Self { dir, api: Server::new(), model: Server::new() };
        let mut cfg = AppConfig::default();
        cfg.privacy.data_sharing = sharing;
        cfg.curated_api.enabled = true;
        cfg.curated_api.base_url = f.api.url.clone();
        cfg.local.base_url = format!("{}/v1", f.model.url);
        settings::save(&f.config(), &cfg).unwrap();
        f
    }
    fn ws(&self) -> PathBuf { self.dir.join("workspace") }
    fn config(&self) -> PathBuf { self.ws().join(".veritas/config.toml") }
    fn global(&self) -> PathBuf { self.dir.join("global.toml") }

    fn set_content(&self, docs: &str, code: &str) {
        *self.api.content.lock().unwrap() = (docs.to_string(), code.to_string());
        self.api.requests.lock().unwrap().clear();
        self.model.requests.lock().unwrap().clear();
    }

    fn run(&self, mode: &str, env: &[(&str, &str)]) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_veritas-ide"));
        if mode == "agent" {
            c.arg("agent").arg("Read files in Rust").arg("--workspace").arg(self.ws());
        } else {
            c.arg("--workspace").arg(self.ws()).args(["edit", "main.rs", "Read files in Rust"]);
        }
        c.current_dir(self.ws()).stdin(Stdio::null());
        for name in [
            "VERITAS_CONFIG", "VERITAS_SESSION", "VERITAS_ALLOW_WRITE", "LOCAL_BASE_URL",
            "LOCAL_MODEL", "LOCAL_TIMEOUT_SECS", "CURATED_API_KEY", "VERITAS_CONTEXT_BUDGET_CHARS",
        ] {
            c.env_remove(name);
        }
        c.env("VERITAS_GLOBAL_CONFIG", self.global());
        c.env("NO_PROXY", "127.0.0.1,localhost");
        for (k, v) in env {
            c.env(k, v);
        }
        c.output().unwrap()
    }

    fn prompt(&self, mode: &str, env: &[(&str, &str)]) -> String {
        self.model.requests.lock().unwrap().clear();
        let out = self.run(mode, env);
        assert!(
            out.status.success(),
            "{} failed: {}\n{}",
            mode,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let requests = self.model.requests.lock().unwrap();
        let req = requests.iter().find(|r| r.path.ends_with("/chat/completions")).expect("model request");
        req.body["messages"][0]["content"].as_str().unwrap().to_string()
    }

    fn auth(&self) -> Option<String> {
        let requests = self.api.requests.lock().unwrap();
        requests.iter().rev().find(|r| r.path == "/v1/query").expect("curated query").auth.clone()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn payload(marker: char, len: usize, end: &str) -> String {
    let mut s: String = std::iter::repeat(marker).take(len - end.chars().count()).collect();
    s.push_str(end);
    s
}

#[test]
fn agent_and_edit_receive_large_docs_and_code_intact() {
    let f = Fixture::new(true);
    let docs = payload('D', 11_000, "END_OF_DOCS");
    let code = payload('C', 20_000, "END_OF_CODE");
    for mode in ["agent", "edit"] {
        f.set_content(&docs, &code);
        let prompt = f.prompt(mode, &[]);
        assert!(prompt.starts_with("[LAYER 1: ETHICS & MORALS FOUNDATION"));
        assert!(prompt.contains(&docs), "{} lost documentation", mode);
        assert!(prompt.contains(&code), "{} lost code", mode);
        assert!(prompt.contains(ci_arch::CURATED_DOCS_SOURCE));
        assert!(prompt.contains(ci_arch::CURATED_CODE_SOURCE));
    }
}

#[test]
fn agent_and_edit_bound_each_slot_and_support_max() {
    let f = Fixture::new(true);
    let docs = "D".repeat(60_000);
    let code = "C".repeat(70_000);
    for mode in ["agent", "edit"] {
        settings::set(&f.config(), "ci.context_budget_chars", "standard").unwrap();
        f.set_content(&docs, &code);
        let prompt = f.prompt(mode, &[]);
        assert_eq!(longest_run(&prompt, 'D'), 12_000);
        assert_eq!(longest_run(&prompt, 'C'), 24_000);

        settings::set(&f.config(), "ci.context_budget_chars", "high").unwrap();
        let prompt = f.prompt(mode, &[]);
        assert_eq!(longest_run(&prompt, 'D'), 24_000);
        assert_eq!(longest_run(&prompt, 'C'), 48_000);

        settings::set(&f.config(), "ci.context_budget_chars", "max").unwrap();
        let prompt = f.prompt(mode, &[]);
        assert!(prompt.contains(&docs));
        assert!(prompt.contains(&code));

        let prompt = f.prompt(mode, &[("VERITAS_CONTEXT_BUDGET_CHARS", "8000")]);
        assert_eq!(longest_run(&prompt, 'D'), 2_000);
        assert_eq!(longest_run(&prompt, 'C'), 4_000);
        assert_eq!(settings::load_file(&f.config()).unwrap().ci.context_budget_chars, Some(0));
    }
}

fn longest_run(text: &str, ch: char) -> usize {
    let mut best = 0;
    let mut current = 0;
    for c in text.chars() {
        if c == ch {
            current += 1;
            best = best.max(current);
        } else {
            current = 0;
        }
    }
    best
}

#[test]
fn data_sharing_off_bypasses_context_and_sends_no_curated_traffic() {
    let f = Fixture::new(false);
    f.set_content("PRIVATE_TEST_DOCS", "PRIVATE_TEST_CODE");
    settings::set(&f.config(), "ci.context_budget_chars", "max").unwrap();
    for mode in ["agent", "edit"] {
        let prompt = f.prompt(mode, &[("CURATED_API_KEY", "dummy-env-key")]);
        assert!(!prompt.contains("[LAYER 1:"));
        assert!(!prompt.contains("PRIVATE_TEST_DOCS"));
        assert!(!prompt.contains("PRIVATE_TEST_CODE"));
    }
    assert_eq!(f.api.connections.load(Ordering::SeqCst), 0);
    assert!(!f.ws().join(".veritas/ci").exists());
}

#[test]
fn cli_uses_environment_key_without_saving_or_printing_it() {
    let f = Fixture::new(true);
    f.set_content("docs", "code");
    for mode in ["agent", "edit"] {
        let out = f.run(mode, &[("CURATED_API_KEY", "dummy-env-key")]);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(f.auth().as_deref(), Some("Bearer dummy-env-key"));
        assert!(!String::from_utf8_lossy(&out.stdout).contains("dummy-env-key"));
        assert!(!String::from_utf8_lossy(&out.stderr).contains("dummy-env-key"));
        assert!(!fs::read_to_string(f.config()).unwrap().contains("dummy-env-key"));

        f.prompt(mode, &[("CURATED_API_KEY", "   ")]);
        assert_eq!(f.auth(), None);
    }

    let mut cfg = settings::load_file(&f.config()).unwrap();
    cfg.curated_api.api_key = Some(SecretString::new("dummy-saved-key"));
    settings::save(&f.config(), &cfg).unwrap();
    for mode in ["agent", "edit"] {
        f.prompt(mode, &[("CURATED_API_KEY", "dummy-env-key")]);
        assert_eq!(f.auth().as_deref(), Some("Bearer dummy-saved-key"));
    }
}

#[test]
fn workspace_inherits_global_context_budget_unless_overridden() {
    let f = Fixture::new(true);
    settings::set(&f.global(), "ci.context_budget_chars", "max").unwrap();
    let docs = "D".repeat(30_000);
    let code = "C".repeat(30_000);
    f.set_content(&docs, &code);
    for mode in ["agent", "edit"] {
        let prompt = f.prompt(mode, &[]);
        assert!(prompt.contains(&docs) && prompt.contains(&code));
    }
    settings::set(&f.config(), "ci.context_budget_chars", "standard").unwrap();
    let prompt = f.prompt("agent", &[]);
    assert_eq!(longest_run(&prompt, 'D'), 12_000);
    assert_eq!(longest_run(&prompt, 'C'), 24_000);
}

#[test]
fn separate_slots_are_unicode_safe_and_independent() {
    let f = Fixture::new(true);
    let mut cfg = AppConfig::default();
    cfg.privacy.data_sharing = true;
    let curated = CuratedContext {
        curated_docs: Some("文".repeat(20_000)),
        curated_code: Some("码".repeat(10_000)),
    };
    let rules: Vec<veritas_ide::rules::RuleSource> = (0..20)
        .map(|i| veritas_ide::rules::RuleSource {
            label: format!("rule{}", i),
            path: PathBuf::from("rule.md"),
            content: format!("Read files in Rust {}", "R".repeat(1_000)),
        })
        .collect();

    match ci_arch::build_turn_context_with_curated(&f.ws(), &cfg, "Read files in Rust", &rules, None, None, &curated).unwrap() {
        CiOutcome::Active(ci) => {
            let docs = ci.rated_items.iter().find(|i| i.source == ci_arch::CURATED_DOCS_SOURCE).unwrap();
            let code = ci.rated_items.iter().find(|i| i.source == ci_arch::CURATED_CODE_SOURCE).unwrap();
            assert_eq!(docs.text.chars().filter(|c| *c == '文').count(), 12_000);
            assert_eq!(code.text.chars().filter(|c| *c == '码').count(), 10_000);
            assert!(!docs.walked && !code.walked);
        }
        CiOutcome::Bypassed => panic!("expected active context"),
    }

    cfg.ci.context_budget_chars = Some(0);
    match ci_arch::build_turn_context_with_curated(&f.ws(), &cfg, "Read files in Rust", &rules, None, None, &curated).unwrap() {
        CiOutcome::Active(ci) => {
            assert_eq!(ci.rated_items.len(), 22);
            assert!(ci.system_block.contains(curated.curated_docs.as_ref().unwrap()));
            assert!(ci.system_block.contains(curated.curated_code.as_ref().unwrap()));
        }
        CiOutcome::Bypassed => panic!("expected active context"),
    }

    cfg.privacy.data_sharing = false;
    assert!(matches!(
        ci_arch::build_turn_context_with_curated(&f.ws(), &cfg, "Read files", &rules, None, None, &curated).unwrap(),
        CiOutcome::Bypassed
    ));
}
