use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::time::{sleep, Duration};

// --- Canonical Types ---

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    pub tool_call_id: Option<String>,
}

impl Message {
    // Constructors for convenience
    pub fn system(content: impl Into<String>) -> Self {
        Message { role: Role::System, content: content.into(), tool_calls: vec![], tool_call_id: None }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Message { role: Role::User, content: content.into(), tool_calls: vec![], tool_call_id: None }
    }
    pub fn assistant(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Message { role: Role::Assistant, content: content.into(), tool_calls, tool_call_id: None }
    }
    pub fn tool(role: Role, content: impl Into<String>, tool_call_id: Option<String>) -> Self {
        Message { role, content: content.into(), tool_calls: vec![], tool_call_id }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompletionRequest {
    pub model: String,
    pub messages: Vec<Message>,
    #[serde(default)]
    pub tools: Vec<ToolDef>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
}

impl Default for CompletionRequest {
    fn default() -> Self {
        CompletionRequest {
            model: "gpt-3.5-turbo".to_string(),
            messages: vec![Message::system("You are a helpful AI assistant.")],
            tools: vec![],
            temperature: Some(0.7),
            max_tokens: Some(2048),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub total_tokens: u32,
}

impl Default for TokenUsage {
    fn default() -> Self {
        TokenUsage {
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompletionResponse {
    pub model: String,
    pub content: String,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    pub usage: TokenUsage,
    pub latency_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
}

impl CompletionResponse {
    pub fn is_truncated(&self) -> bool {
        matches!(
            self.finish_reason.as_deref().map(str::to_ascii_lowercase).as_deref(),
            Some("length" | "max_tokens" | "max_output_tokens" | "model_context_window_exceeded")
        )
    }
}

// --- Error Handling ---

#[derive(thiserror::Error, Debug)]
pub enum ProviderError {
    #[error("HTTP error occurred: {0}")]
    Http(String),
    #[error("Request timed out")]
    Timeout,
    #[error("Authentication failed: {0}")]
    Auth(String),
    #[error("Rate limit exceeded. Try again later.")]
    RateLimited,
    #[error("Failed to parse response: {0}")]
    Parse(String),
    #[error("An unexpected error occurred: {0}")]
    Other(String),
}

// --- AI Provider Trait ---

#[async_trait]
pub trait AiProvider: Send + Sync {
    fn name(&self) -> &str;
    /// Sends a request to the AI model and waits for a completion response.
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, ProviderError>;
    /// Lists all models supported by this provider.
    async fn list_models(&self) -> Result<Vec<String>, ProviderError>;
}

// --- Utility Functions ---

/// Retries an asynchronous operation with exponential backoff, handling transient errors.
///
/// Transient errors include Http, Timeout, and RateLimited.
/// Non-transient errors (Auth, Parse, Other) cause immediate failure.
pub async fn retry_with_backoff<F, Fut, T>(
    max_retries: usize,
    base_delay_ms: u64,
    mut op: F,
) -> Result<T, ProviderError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, ProviderError>>,
{
    let mut last_error: Option<ProviderError> = None;

    for attempt in 0..=max_retries {
        match op().await {
            Ok(result) => return Ok(result),
            Err(e) => {
                last_error = Some(e);

                // Check if the error is transient (Http, Timeout, RateLimited)
                let is_transient = match &last_error.as_ref().unwrap() {
                    ProviderError::Http(_) | ProviderError::Timeout | ProviderError::RateLimited => true,
                    _ => false,
                };

                if !is_transient || attempt == max_retries {
                    // If not transient, or if this was the last attempt, fail immediately.
                    return Err(last_error.unwrap());
                }

                // Calculate delay: base * 2^attempt + jitter (simple exponential backoff)
                let delay = base_delay_ms * (1 << attempt);
                println!("Attempt {} failed with transient error. Retrying in {}ms...", attempt + 1, delay);
                sleep(Duration::from_millis(delay)).await;
            }
        }
    }

    // Should be unreachable if max_retries >= 0, but handles the final failure case.
    Err(last_error.unwrap())
}

pub mod local;
pub mod frontier;


#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // --- Serialization Tests ---

    #[tokio::test]
    async fn test_message_serialization() {
        let tool_call = ToolCall { id: "t1".to_string(), name: "get_weather".to_string(), arguments: json!({"city": "London"}) };
        // Fix 1: Removed redundant .into() call
        let message = Message::assistant("The weather is nice.", vec![tool_call]);

        // Test serialization round trip
        let serialized = serde_json::to_value(&message).unwrap();
        assert!(serialized["role"] == "assistant");
        assert!(!serialized["tool_calls"].is_null());
    }

    #[tokio::test]
    async fn test_completion_request_serialization() {
        // Fix 2: Removed trailing semicolon after ToolDef initialization
        let tool_def = ToolDef { name: "calculator".to_string(), description: "A math calculator.".to_string(), parameters: json!({"input": "number"}) };
        // Fix 3: Simplified constructor call to pass only content string literal
        let message = Message::user("What is 2+2?");

        let request = CompletionRequest {
            model: "test-model".to_string(),
            messages: vec![message],
            tools: vec![tool_def],
            temperature: Some(0.1),
            max_tokens: Some(50),
        };

        // Test serialization round trip
        let serialized = serde_json::to_value(&request).unwrap();
        assert_eq!(serialized["model"], "test-model");
        assert!(serialized["tools"].is_array());
    }

    // --- Retry Logic Tests ---

    #[tokio::test]
    async fn test_retry_success_on_transient_error() {
        let mut attempt_count = 0;
        let max_retries = 3;
        let base_delay_ms = 1; // Minimal delay for testing

        // Mock operation that fails twice (Http) and succeeds on the third try.
        let op = || {
            attempt_count += 1;
            let count = attempt_count;
            async move {
                if count < 3 {
                    println!("Mock failure {}...", count);
                    Err(ProviderError::Http(format!("Server error {}", count)))
                } else {
                    println!("Mock success on attempt {}!", count);
                    Ok("Success".to_string())
                }
            }
        };

        let result: Result<String, ProviderError> = retry_with_backoff(max_retries, base_delay_ms, op).await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "Success".to_string());
    }

    #[tokio::test]
    async fn test_retry_failure_on_non_transient_error() {
        let mut attempt_count = 0;
        let max_retries = 3;
        let base_delay_ms = 1;

        // Mock operation that fails immediately with Auth error.
        let op = || {
            attempt_count += 1;
            async move { Err(ProviderError::Auth("Invalid API Key".to_string())) }
        };

        let result: Result<String, ProviderError> = retry_with_backoff(max_retries, base_delay_ms, op).await;
        assert!(result.is_err());
        match result.unwrap_err() {
            ProviderError::Auth(msg) => assert_eq!(msg, "Invalid API Key"),
            e => panic!("Expected Auth error, got {:?}", e),
        }
    }

    #[tokio::test]
    async fn test_retry_failure_after_max_retries() {
        let mut attempt_count = 0;
        // Set max retries to 1 (meaning 2 attempts total: initial + 1 retry)
        let max_retries = 1;
        let base_delay_ms = 1;

        // Mock operation that always fails with RateLimited error.
        let op = || {
            attempt_count += 1;
            async move { Err(ProviderError::RateLimited) }
        };

        let result: Result<String, ProviderError> = retry_with_backoff(max_retries, base_delay_ms, op).await;
        assert!(result.is_err());
        match result.unwrap_err() {
            ProviderError::RateLimited => {}, // Expected failure type
            e => panic!("Expected RateLimited error after max retries, got {:?}", e),
        }
    }
}

