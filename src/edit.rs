//! Single-file editing with the same opt-in Continual Intelligence gate as the agent.
use anyhow::{bail, ensure, Result};
use std::path::Path;

use crate::config::AppConfig;
use crate::provider::{AiProvider, CompletionRequest, Message};
use crate::workspace::Workspace;

pub const EDIT_INSTRUCTION: &str =
    "Edit the supplied file according to the instruction. Return only the complete updated file content, without Markdown fences or explanations.";

#[derive(Debug, Clone)]
pub struct EditResult {
    pub before: String,
    pub after: String,
    pub applied: bool,
}

fn curated_specialty(cfg: &AppConfig, language: &str) -> String {
    match language {
        "rust" | "go" | "python" => language.to_string(),
        _ => cfg.curated_api.specialty.clone(),
    }
}

pub async fn run_edit(
    root: &Path,
    cfg: &AppConfig,
    provider: &dyn AiProvider,
    model: &str,
    file: &str,
    instruction: &str,
    apply: bool,
) -> Result<EditResult> {
    let shared_at_start = cfg.privacy.data_sharing;
    let result = run_edit_inner(root, cfg, provider, model, file, instruction, apply).await;
    if shared_at_start && cfg.privacy.data_sharing {
        match &result {
            Ok(_) => crate::feedback::report(root, cfg, true, "", file, true),
            Err(e) => {
                let category = crate::feedback::sanitize_reason(false, &format!("{:#}", e));
                let reason = if category == "unspecified_failure" { "model_error" } else { category };
                crate::feedback::report(root, cfg, false, reason, file, true);
            }
        }
    }
    result
}

async fn run_edit_inner(
    root: &Path,
    cfg: &AppConfig,
    provider: &dyn AiProvider,
    model: &str,
    file: &str,
    instruction: &str,
    apply: bool,
) -> Result<EditResult> {
    let ws = Workspace::new(root)?;
    let path = crate::agent::checked_path(root, file)?;
    ensure!(path != root, "A file path is required");
    let before = std::fs::read_to_string(&path)?;

    let system = if cfg.privacy.data_sharing {
        let language = crate::feedback::file_language(root, file);
        let project_rules = crate::rules::load_rules(root).unwrap_or_default();
        let last_err = crate::runner::load_last_run(root)
            .ok()
            .flatten()
            .filter(|r| r.exit_code != 0)
            .map(|r| crate::runner::format_run_record(&r));
        let mentions = crate::mentions::resolve_mentions(root, instruction)
            .unwrap_or_default()
            .format_context();

        let curated_text = if cfg.curated_api.enabled {
            let client = crate::context_api::ContextApiClient::new(
                &cfg.curated_api.base_url,
                cfg.curated_api.api_key.clone(),
            )
            .with_data_share_opt_in(true);
            // Only fixed vocabulary leaves the machine: no file contents or paths.
            let local_terms = format!("{} {} {}", language, instruction, before);
            let query = crate::context_api::private_curated_query(&local_terms);
            match client.query(&curated_specialty(cfg, language), &query).await {
                Ok(resp) => {
                    let parts: Vec<String> = [resp.doc_context, resp.code_context]
                        .into_iter()
                        .flatten()
                        .filter(|s| !s.trim().is_empty())
                        .collect();
                    if parts.is_empty() {
                        None
                    } else {
                        Some(parts.join("\n\n"))
                    }
                }
                Err(e) => {
                    eprintln!("Curated context unavailable; continuing with local editing. ({})", e);
                    None
                }
            }
        } else {
            None
        };

        let ci_prompt = format!("{} {}", language, instruction);
        match crate::ci_arch::build_turn_context(
            root,
            cfg,
            &ci_prompt,
            &project_rules,
            if mentions.is_empty() { None } else { Some(mentions.as_str()) },
            last_err.as_deref(),
            curated_text.as_deref(),
        )? {
            crate::ci_arch::CiOutcome::Active(ci) => {
                let mut system = format!("{}\n\n{}", ci.system_block, EDIT_INSTRUCTION);
                // The rated-context budget may omit curated material. Keep the
                // fetched reference available, clearly marked as unverified.
                if let Some(curated) = curated_text.as_deref() {
                    if !ci.rated_items.iter().any(|item| item.source == "CuratedKnowledgeAPI") {
                        system.push_str(&format!(
                            "\n\n[CuratedKnowledgeAPI — UNVERIFIED UNTIL WALKED LOCALLY]\n{}",
                            curated.chars().take(1600).collect::<String>()
                        ));
                    }
                }
                system
            }
            crate::ci_arch::CiOutcome::Bypassed => EDIT_INSTRUCTION.to_string(),
        }
    } else {
        // BYPASSED: direct local-model mode; no CI stack, curated API, or feedback.
        EDIT_INSTRUCTION.to_string()
    };

    let request = CompletionRequest {
        model: model.to_string(),
        messages: vec![
            Message::system(system),
            Message::user(format!(
                "File: {}\nInstruction: {}\n\nCurrent content:\n{}",
                file, instruction, before
            )),
        ],
        tools: Vec::new(),
        temperature: Some(0.2),
        max_tokens: Some(8192),
    };
    let response = provider.complete(&request).await?;
    crate::output_guard::check_finish(&response)?;
    let after = crate::output_guard::prepare_file(file, Some(&before), &response.content, true)?;

    if apply {
        if std::fs::read_to_string(&path)? != before {
            bail!("The file changed while the edit was being generated; no changes were written");
        }
        ws.write_atomic_with_backup(file, &after)?;
    }
    Ok(EditResult { before, after, applied: apply })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{CompletionResponse, ProviderError, TokenUsage};
    use serde_json::{json, Value};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("veritas_edit_{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&p).unwrap();
            Self(p.canonicalize().unwrap())
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct MockModel {
        content: String,
        finish: Option<String>,
        requests: Mutex<Vec<CompletionRequest>>,
    }
    impl MockModel {
        fn new(content: &str, finish: &str) -> Self {
            Self {
                content: content.into(),
                finish: Some(finish.into()),
                requests: Mutex::new(Vec::new()),
            }
        }
    }
    #[async_trait::async_trait]
    impl AiProvider for MockModel {
        fn name(&self) -> &str { "mock" }
        async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, ProviderError> {
            self.requests.lock().unwrap().push(req.clone());
            Ok(CompletionResponse {
                model: req.model.clone(),
                content: self.content.clone(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                latency_ms: 0,
                finish_reason: self.finish.clone(),
            })
        }
        async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
            Ok(Vec::new())
        }
    }

    struct Api {
        url: String,
        requests: Arc<Mutex<Vec<(String, Value)>>>,
        connections: Arc<AtomicUsize>,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }
    impl Api {
        fn new(mode: &'static str) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let requests = Arc::new(Mutex::new(Vec::new()));
            let connections = Arc::new(AtomicUsize::new(0));
            let stop = Arc::new(AtomicBool::new(false));
            let (rq, cn, st) = (requests.clone(), connections.clone(), stop.clone());
            let thread = std::thread::spawn(move || {
                while !st.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            cn.fetch_add(1, Ordering::SeqCst);
                            stream.set_nonblocking(false).unwrap();
                            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                            let mut data = Vec::new();
                            let mut buf = [0u8; 2048];
                            let mut complete = false;
                            while !complete {
                                let n = match stream.read(&mut buf) {
                                    Ok(0) | Err(_) => break,
                                    Ok(n) => n,
                                };
                                data.extend_from_slice(&buf[..n]);
                                if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                                    let headers = String::from_utf8_lossy(&data[..pos]).to_ascii_lowercase();
                                    let len: usize = headers.lines()
                                        .find_map(|l| l.strip_prefix("content-length:"))
                                        .map(|v| v.trim().parse().unwrap())
                                        .unwrap_or(0);
                                    if data.len() >= pos + 4 + len {
                                        let text = String::from_utf8_lossy(&data);
                                        let path = text.split_whitespace().nth(1).unwrap_or("").to_string();
                                        let body = serde_json::from_slice(&data[pos + 4..pos + 4 + len])
                                            .unwrap_or(Value::Null);
                                        rq.lock().unwrap().push((path, body));
                                        complete = true;
                                    }
                                }
                            }
                            let path = rq.lock().unwrap().last().map(|r| r.0.clone()).unwrap_or_default();
                            let (status, body) = if path == "/v1/query" {
                                match mode {
                                    "error" => ("500 Internal Server Error", "{}".to_string()),
                                    "empty" => ("200 OK", json!({"doc_context":null,"code_context":null}).to_string()),
                                    _ => ("200 OK", json!({
                                        "doc_context":"CURATED_REFERENCE: use iterators for files.",
                                        "code_context":"fn curated_example() {}"
                                    }).to_string()),
                                }
                            } else {
                                ("200 OK", "{}".to_string())
                            };
                            let response = format!(
                                "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                status, body.len(), body
                            );
                            let _ = stream.write_all(response.as_bytes());
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(e) => panic!("mock API failed: {}", e),
                    }
                }
            });
            Self { url, requests, connections, stop, thread: Some(thread) }
        }
        fn config(&self, temp: &Temp, sharing: bool) -> AppConfig {
            let mut cfg = AppConfig::default();
            cfg.privacy.data_sharing = sharing;
            cfg.curated_api.enabled = true;
            cfg.curated_api.base_url = self.url.clone();
            crate::settings::save(&temp.0.join(".veritas/config.toml"), &cfg).unwrap();
            cfg
        }
        fn get(&self, path: &str) -> Vec<Value> {
            self.requests.lock().unwrap().iter()
                .filter(|(p, _)| p == path)
                .map(|(_, b)| b.clone())
                .collect()
        }
    }
    impl Drop for Api {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    const ORIGINAL: &str = "fn main() {}\n";
    const UPDATED: &str = "fn main() { println!(\"hello\"); }\n";

    fn fixture() -> Temp {
        let t = Temp::new();
        std::fs::write(t.0.join("private_file.rs"), ORIGINAL).unwrap();
        t
    }

    #[tokio::test]
    async fn edit_with_data_sharing_uses_curated_context_and_ci_stack() {
        let t = fixture();
        let api = Api::new("ok");
        let cfg = api.config(&t, true);
        let model = MockModel::new(UPDATED, "stop");
        let result = run_edit(&t.0, &cfg, &model, "m", "private_file.rs", "Read files using iterators", true)
            .await.unwrap();
        assert!(result.applied);
        assert_eq!(std::fs::read_to_string(t.0.join("private_file.rs")).unwrap(), UPDATED);

        let queries = api.get("/v1/query");
        assert_eq!(queries.len(), 1);
        assert_eq!(queries[0]["specialty"], "rust");
        assert!(queries[0]["query"].as_str().unwrap().contains("iterators"));
        assert!(!queries[0].to_string().contains("private_file"));

        {
            let requests = model.requests.lock().unwrap();
            let system = &requests[0].messages[0].content;
            assert!(system.starts_with("[LAYER 1: ETHICS & MORALS FOUNDATION"), "{}", system);
            assert!(system.contains("[LAYER 7:"));
            assert!(system.contains("CURATED_REFERENCE"));
            assert!(system.contains(EDIT_INSTRUCTION));
        }
        crate::feedback::flush();
        let feedback = api.get("/v1/feedback");
        assert_eq!(feedback, vec![json!({
            "outcome":"success",
            "reason":"completed",
            "language":"rust",
            "version":env!("CARGO_PKG_VERSION")
        })]);
    }

    #[tokio::test]
    async fn edit_without_data_sharing_makes_no_curated_or_feedback_requests() {
        for content in [UPDATED, "fn main() {"] {
            let t = fixture();
            let api = Api::new("ok");
            let cfg = api.config(&t, false);
            assert!(!AppConfig::default().privacy.data_sharing);
            let model = MockModel::new(content, "stop");
            let result = run_edit(&t.0, &cfg, &model, "m", "private_file.rs", "Change main", true).await;
            assert_eq!(result.is_ok(), content == UPDATED);
            crate::feedback::flush();
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert_eq!(api.connections.load(Ordering::SeqCst), 0);
            let requests = model.requests.lock().unwrap();
            assert_eq!(requests[0].messages[0].content, EDIT_INSTRUCTION);
            assert!(!t.0.join(".veritas/ci").exists());
        }
    }

    #[tokio::test]
    async fn edit_selects_curated_pack_for_target_file_language() {
        let t = fixture();
        std::fs::write(t.0.join("app.py"), "print('old')\n").unwrap();
        let api = Api::new("ok");
        let cfg = api.config(&t, true);
        let model = MockModel::new("print('new')\n", "stop");
        run_edit(&t.0, &cfg, &model, "m", "app.py", "Change the message", false).await.unwrap();
        assert_eq!(api.get("/v1/query")[0]["specialty"], "python");
        assert_eq!(std::fs::read_to_string(t.0.join("app.py")).unwrap(), "print('old')\n");
        crate::feedback::flush();
    }

    #[tokio::test]
    async fn edit_falls_back_when_curated_api_fails_or_has_no_hits() {
        for mode in ["error", "empty", "offline"] {
            let t = fixture();
            let api = Api::new(mode);
            let mut cfg = api.config(&t, true);
            if mode == "offline" {
                let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                cfg.curated_api.base_url = format!("http://{}", listener.local_addr().unwrap());
                drop(listener);
            }
            let model = MockModel::new(UPDATED, "stop");
            run_edit(&t.0, &cfg, &model, "m", "private_file.rs", "Change main", true).await.unwrap();
            assert_eq!(std::fs::read_to_string(t.0.join("private_file.rs")).unwrap(), UPDATED);
            assert!(model.requests.lock().unwrap()[0].messages[0].content
                .starts_with("[LAYER 1: ETHICS & MORALS FOUNDATION"));
            crate::feedback::flush();
        }
    }

    #[tokio::test]
    async fn edit_rejects_truncated_and_invalid_output_and_reports_failure() {
        let fence = "\u{60}".repeat(3);
        let unclosed = format!("{}rust\nfn main() {{}}\n", fence);
        let cases = [
            (UPDATED, "length", "token limit"),
            ("fn main() {\n", "stop", "unbalanced braces"),
            (unclosed.as_str(), "stop", "unclosed Markdown"),
            ("fn main() { <unused56> }\n", "stop", "leaked control token"),
            ("", "stop", "empty file"),
        ];
        for (content, finish, expected) in cases {
            let t = fixture();
            let api = Api::new("ok");
            let cfg = api.config(&t, true);
            let model = MockModel::new(content, finish);
            let error = run_edit(&t.0, &cfg, &model, "m", "private_file.rs", "Change main", true)
                .await.unwrap_err();
            assert!(format!("{:#}", error).contains(expected), "{}", error);
            assert_eq!(std::fs::read_to_string(t.0.join("private_file.rs")).unwrap(), ORIGINAL);
            assert!(!t.0.join("private_file.bak").exists());
            crate::feedback::flush();
            let feedback = api.get("/v1/feedback");
            assert_eq!(feedback.len(), 1);
            assert_eq!(feedback[0]["outcome"], "failure");
            assert_ne!(feedback[0]["reason"], "completed");
            assert_eq!(feedback[0].as_object().unwrap().len(), 4);
        }
    }

    #[tokio::test]
    async fn edit_unwraps_fenced_output_and_strips_trailing_token() {
        let t = fixture();
        let cfg = AppConfig::default();
        let fence = "\u{60}".repeat(3);
        let content = format!("{}rust\n{}{}<unused56>", fence, UPDATED, fence);
        let model = MockModel::new(&content, "stop");
        run_edit(&t.0, &cfg, &model, "m", "private_file.rs", "Change main", true).await.unwrap();
        assert_eq!(std::fs::read_to_string(t.0.join("private_file.rs")).unwrap(), UPDATED);
    }
}
