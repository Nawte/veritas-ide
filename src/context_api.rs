use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use reqwest::Client;

// --- Response Structs ---

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackInfo {
    pub specialty: String,
    pub pack_version: String,
    pub sha256: Option<String>,
    pub signature_ok: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub ok: bool,
    pub gateway_version: Option<String>,
    pub packs: Vec<PackInfo>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryRequest {
    pub specialty: String,
    pub query: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryResponse {
    pub request_id: Option<String>,
    pub specialty: Option<String>,
    pub pack_version: Option<String>,
    pub doc_context: Option<String>,
    pub code_context: Option<String>,
}

// --- API Client ---

/// Client for interacting with the Curated Knowledge Pack API.
pub struct ContextApiClient {
    base_url: String,
    api_key: Option<crate::config::SecretString>,
    data_share_opt_in: bool,
    http: reqwest::Client,
}

impl ContextApiClient {
    /// Creates a new client instance (data sharing defaults to false / opt-in OFF).
    pub fn new(base_url: impl Into<String>, api_key: Option<crate::config::SecretString>) -> Self {
        ContextApiClient {
            base_url: base_url.into(),
            api_key,
            data_share_opt_in: false,
            http: Client::new(),
        }
    }

    /// Configures whether to send X-Data-Share-Opt-In: true (2x boost opt-in) or false.
    pub fn with_data_share_opt_in(mut self, opt_in: bool) -> Self {
        self.data_share_opt_in = opt_in;
        self
    }

    /// Returns the X-Data-Share-Opt-In header value that will be sent on queries.
    pub fn data_share_header_value(&self) -> &'static str {
        if self.data_share_opt_in { "true" } else { "false" }
    }

    /// Checks the health status of the API gateway. GET /v1/health
    pub async fn health(&self) -> Result<HealthResponse> {
        let url = format!("{}/v1/health", self.base_url);
        println!("Checking API health at: {}", url);

        let response = self.http.get(&url).send().await?
            .error_for_status()?
            .json::<HealthResponse>()
            .await?;
        Ok(response)
    }

    /// Queries the knowledge base for context related to a specialty and query. POST /v1/query
    pub async fn query(&self, specialty: &str, query: &str) -> Result<QueryResponse> {
        let url = format!("{}/v1/query", self.base_url);

        let request_body = QueryRequest {
            specialty: specialty.to_string(),
            query: query.to_string(),
        };

        let mut builder = self.http
            .post(&url)
            .timeout(std::time::Duration::from_secs(30))
            .header("X-Data-Share-Opt-In", self.data_share_header_value());

        // Add Bearer token if API key is available
        if let Some(key) = &self.api_key {
            println!("Using API Key for authenticated query.");
            builder = builder.bearer_auth(key.expose());
        }

        let response = builder.json(&request_body).send().await?
            .error_for_status()?
            .json::<QueryResponse>().await?;

        Ok(response)
    }
}

/// Reduce a local prompt to generic programming terms from a fixed vocabulary.
/// Only these constant terms are sent to the Curated Knowledge Pack API.
pub fn private_curated_query(prompt: &str) -> String {
    const TERMS: &str = "rust go python javascript typescript java csharp cpp sql html css bash \
        async await future futures tokio asyncio pin send sync thread threads threading safety \
        concurrency concurrent parallel mutex lock locks channel channels goroutine goroutines \
        context cancellation lifetime lifetimes borrow borrowing ownership reference references \
        trait traits generic generics struct structs enum enums interface interfaces class classes \
        function functions closure closures iterator iterators collection collections vector vec \
        array arrays list lists map hashmap dictionary dict set tuple option result error errors \
        handling exception exceptions panic unwrap match pattern patterns string strings bytes \
        encoding utf8 unicode json toml yaml xml csv serialize serialization deserialize serde \
        file files filesystem directory path paths read write writing reading io stream streams \
        buffer socket sockets network networking http https tcp udp websocket websockets server \
        client request response api rest graphql database databases sqlite postgres postgresql \
        mysql transaction transactions query queries index indexes migration cache caching memory \
        allocation pointer pointers arc rc box clone copy unsafe ffi macro macros module modules \
        package packages crate crates cargo pip dependency dependencies build compile compiler \
        test tests testing unit integration mock benchmark debug debugging logging logger \
        cli command arguments argument parsing parser parse regex sorting sort search algorithm \
        algorithms graph tree trees queue stack heap recursion loop loops math random time date \
        datetime timer timeout retry retries authentication authorization encryption hash hashing \
        crypto security validation gui window windows linux macos terminal console process \
        processes subprocess environment config configuration image images audio compression \
        zip binary bits integer integers float floats number numbers type types conversion \
        casting inheritance polymorphism decorator decorators generator generators comprehension \
        pandas numpy flask django fastapi react node docker git performance optimization \
        optimization optimize refactor refactoring architecture design input output printing \
        web frontend backend routing router middleware session sessions cookie cookies \
        upload download email csv xml pdf csv spreadsheet automation script scripting";
    let mut out: Vec<&'static str> = Vec::new();
    for word in prompt.split(|c: char| !c.is_alphanumeric()) {
        if word.is_empty() { continue; }
        let lower = word.to_lowercase();
        if let Some(term) = TERMS.split_whitespace().find(|t| *t == lower) {
            if !out.contains(&term) {
                out.push(term);
            }
        }
        if out.len() >= 12 { break; }
    }
    if out.is_empty() {
        "programming fundamentals".to_string()
    } else {
        out.join(" ")
    }
}

// --- Context Packer ---

/// Utility for deterministically packing context from various sources within strict character limits.
pub struct ContextPacker {
    max_total_chars: usize,
    max_doc_chars: usize,
    max_code_chars: usize,
}

impl ContextPacker {
    pub fn new(max_total_chars: usize, max_doc_chars: usize, max_code_chars: usize) -> Self {
        ContextPacker {
            max_total_chars,
            max_doc_chars,
            max_code_chars,
        }
    }

    /// Helper function to safely take N characters from a string.
    fn take_chars(s: &str, max_chars: usize) -> String {
        s.chars().take(max_chars).collect()
    }

    /// Deterministically truncates and packs workspace files + curated docs + curated code.
    pub fn pack(&self, workspace_snippets: &[(String, String)], doc_context: &str, code_context: &str) -> String {
        let mut packed_content = String::new();
        let total_chars = self.max_total_chars;

        // 1. Pack Workspace Snippets (Highest Priority/Most Variable)
        let mut current_char_count = 0;
        let mut snippet_buffer: Vec<String> = Vec::new();

        for (label, content) in workspace_snippets {
            // Estimate space needed for the snippet + headers. We reserve minimum space for doc/code headers.
            let required_space = label.len() + content.len() + 6; // Approx length of "--- {} ---\n"
            if current_char_count + required_space <= total_chars - self.max_doc_chars - self.max_code_chars {
                snippet_buffer.push(format!("--- {} ---\n{}\n", label, content));
            } else if current_char_count + required_space <= total_chars {
                 // If it might be the last snippet and fits everything (less strict check)
                 snippet_buffer.push(format!("--- {} ---\n{}\n", label, content));
            } else {
                break; // Cannot fit more snippets
            }
        }

        for s in snippet_buffer {
            packed_content.push_str(&s);
            current_char_count += s.chars().count();
        }


        // 2. Pack Document Context (Medium Priority)
        let doc_header = "\n[DOC CONTEXT]: ";
        if current_char_count < total_chars && !doc_context.is_empty() {
            let remaining_space = total_chars - current_char_count;
            // Calculate effective limit: min(max allowed, space left after headers)
            let effective_doc_limit = (remaining_space.saturating_sub(doc_header.len())).min(self.max_doc_chars);

            let truncated_doc = Self::take_chars(doc_context, effective_doc_limit);
            packed_content.push_str(&format!("{}{}\n", doc_header, truncated_doc));
            current_char_count += doc_header.len() + truncated_doc.chars().count();

        }


        // 3. Pack Code Context (Lowest Priority)
        let code_header = "\n[CODE CONTEXT]: ";
        if current_char_count < total_chars && !code_context.is_empty() {
            let remaining_space = total_chars - current_char_count;
            // Calculate effective limit: min(max allowed, space left after headers)
            let effective_code_limit = (remaining_space.saturating_sub(code_header.len())).min(self.max_code_chars);

            let truncated_code = Self::take_chars(code_context, effective_code_limit);
            packed_content.push_str(&format!("{}{}\n", code_header, truncated_code));
            current_char_count += code_header.len() + truncated_code.chars().count();
        }

        // Final check to ensure we didn't exceed the total limit (should be handled by logic above)
        Self::take_chars(&packed_content, total_chars)
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    // --- Test ContextApiClient ---

    #[tokio::test]
    async fn test_health_response_deserialization() -> Result<()> {
        let json_data = r#"{"ok": true, "gateway_version": "v2.1", "packs": [{"specialty": "Rust", "pack_version": "1.0", "sha256": null, "signature_ok": true}, {"specialty": "WebAssembly", "pack_version": "0.9", "sha256": "abcde", "signature_ok": false}]}"#;
        let response: HealthResponse = serde_json::from_str(json_data).expect("Failed to deserialize HealthResponse");

        assert!(response.ok);
        assert_eq!(response.gateway_version, Some("v2.1".to_string()));
        assert_eq!(response.packs.len(), 2);
        assert_eq!(response.packs[0].specialty, "Rust");
        Ok(())
    }

    #[tokio::test]
    async fn test_query_response_deserialization() -> Result<()> {
        let json_data = r#"{"request_id": "uuid-123", "specialty": "System Programming", "pack_version": "2.5", "doc_context": "The memory model is complex.", "code_context": "fn main() { println!(); }"}"#;
        let response: QueryResponse = serde_json::from_str(json_data).expect("Failed to deserialize QueryResponse");

        assert!(response.request_id.is_some());
        assert_eq!(response.specialty, Some("System Programming".to_string()));
        assert_eq!(response.doc_context, Some("The memory model is complex.".to_string()));
        Ok(())
    }

    // --- Test ContextPacker ---

    #[test]
    fn test_packer_basic_truncation() {
        let packer = ContextPacker::new(100, 30, 30);
        let snippets = vec![("FileA".to_string(), "short content".to_string())];
        let doc = "This is a very long document context that should be truncated.".repeat(2); // Make it longer
        let code = "fn main() { /* lots of code */ }".repeat(2);

        // Total length check: Snippet (approx 30) + Doc (max 30) + Code (max 30) < 100
        let packed = packer.pack(&snippets, &doc, &code);
        assert!(packed.len() > 50 && packed.len() <= 100);

        // Test extreme truncation (Total limit is very small)
        let tight_packer = ContextPacker::new(20, 10, 10);
        let long_doc = "A".repeat(50);
        let long_code = "B".repeat(50);

        // Only the first few characters should remain due to total limit of 20.
        let packed_tight = tight_packer.pack(&snippets, &long_doc, &long_code);
        assert!(packed_tight.len() <= 20);
    }

    #[test]
    fn test_packer_priority_and_budgeting() {
        // Using specific budget to ensure headers and content fit cleanly
        let packer = ContextPacker::new(160, 50, 50);

        // Snippets are short enough to fit entirely (e.g., ~30 chars total)
        let snippets = vec![("A".to_string(), "content A".to_string())];

        // Doc context is long (100 chars), Code context is long (100 chars).
        let doc = "D".repeat(100);
        let code = "C".repeat(100);

        let packed = packer.pack(&snippets, &doc, &code);

        // Check that the content is dominated by the limited context sections
        assert!(packed.contains("[DOC CONTEXT]:"));
        assert!(packed.contains("[CODE CONTEXT]:"));

        // Since we set max_total_chars=160 and headers are ~30 chars, 
        // Doc + Code should fill up to 160 characters respecting their individual limits (50 each).
        let total_char_count = packed.chars().count();
        assert!(total_char_count > 120 && total_char_count <= 160);
    }
    #[test]
    fn test_private_curated_query_sends_only_generic_terms() {
        let q = private_curated_query("Alice private_project C:\\Users\\Alice\\secret.rs async futures xai-dummy");
        assert_eq!(q, "async futures");
        assert_eq!(private_curated_query("Alice"), "programming fundamentals");
    }
}
