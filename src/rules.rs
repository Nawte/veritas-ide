//! Project rules (.veritasrules and .veritas/rules/*.md) and workspace ignore (.veritasignore).
use anyhow::{anyhow, Result};
use std::fs;
use std::path::{Path, PathBuf};

/// Starter template written by `veritas-ide rules init`.
pub const DEFAULT_RULES_TEMPLATE: &str = "# Veritas IDE Project Rules (.veritasrules)
# These rules are automatically discovered and injected when Continual Intelligence
# architecture is enabled (or viewed via `veritas-ide rules show`).

- Keep changes minimal, idiomatic, and well-tested.
- Never hardcode secrets, API keys, or credentials.
- Preserve existing public APIs and verify with tests after edits.
";

/// Starter template written for `.veritasignore`.
pub const DEFAULT_IGNORE_TEMPLATE: &str = "# Veritas IDE Workspace Ignore (.veritasignore)
# Matching files and directories are excluded from workspace listing, search, and @ mentions.
.git/
target/
node_modules/
dist/
build/
.env
.env.*
*.log
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleSource {
    pub label: String,
    pub path: PathBuf,
    pub content: String,
}

/// Discovers `.veritasrules` at the workspace root and all `.veritas/rules/*.md` files (sorted).
pub fn load_rules(root: &Path) -> Result<Vec<RuleSource>> {
    let mut sources = Vec::new();
    let root_rules = root.join(".veritasrules");
    if root_rules.is_file() {
        let content = fs::read_to_string(&root_rules)?;
        if !content.trim().is_empty() {
            sources.push(RuleSource {
                label: ".veritasrules".to_string(),
                path: root_rules,
                content,
            });
        }
    }

    let rules_dir = root.join(".veritas").join("rules");
    if rules_dir.is_dir() {
        let mut entries: Vec<PathBuf> = fs::read_dir(&rules_dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.eq_ignore_ascii_case("md"))
                        .unwrap_or(false)
            })
            .collect();
        entries.sort();
        for path in entries {
            let content = fs::read_to_string(&path)?;
            if !content.trim().is_empty() {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("rule.md");
                sources.push(RuleSource {
                    label: format!(".veritas/rules/{}", name),
                    path,
                    content,
                });
            }
        }
    }
    Ok(sources)
}

/// Renders all discovered rules into a single formatted string.
pub fn format_rules(sources: &[RuleSource]) -> String {
    if sources.is_empty() {
        return String::new();
    }
    sources
        .iter()
        .map(|s| format!("--- {} ---\n{}", s.label, s.content.trim()))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Initializes `.veritasrules`, `.veritas/rules/`, and `.veritasignore` if not already present.
pub fn init_rules(root: &Path) -> Result<String> {
    let mut created = Vec::new();
    let rules_path = root.join(".veritasrules");
    if !rules_path.exists() {
        fs::write(&rules_path, DEFAULT_RULES_TEMPLATE)?;
        created.push(".veritasrules".to_string());
    }
    let rules_dir = root.join(".veritas").join("rules");
    if !rules_dir.exists() {
        fs::create_dir_all(&rules_dir)?;
        created.push(".veritas/rules/".to_string());
    }
    let ignore_path = root.join(".veritasignore");
    if !ignore_path.exists() {
        fs::write(&ignore_path, DEFAULT_IGNORE_TEMPLATE)?;
        created.push(".veritasignore".to_string());
    }
    if created.is_empty() {
        Ok("Project rules already initialized (.veritasrules, .veritas/rules/, .veritasignore).".to_string())
    } else {
        Ok(format!("Initialized: {}", created.join(", ")))
    }
}

/// Parsed `.veritasignore` matcher.
#[derive(Debug, Clone)]
pub struct IgnoreMatcher {
    patterns: Vec<String>,
}

impl IgnoreMatcher {
    /// Loads `.veritasignore` from workspace root (plus built-in safety ignores for .env* and VCS/build dirs).
    pub fn load(root: &Path) -> Self {
        let mut patterns = vec![
            ".git/".to_string(),
            "target/".to_string(),
            "node_modules/".to_string(),
            ".idea/".to_string(),
            ".vscode/".to_string(),
            ".env".to_string(),
            ".env.*".to_string(),
        ];
        let ignore_file = root.join(".veritasignore");
        if let Ok(text) = fs::read_to_string(&ignore_file) {
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                patterns.push(trimmed.replace('\\', "/"));
            }
        }
        IgnoreMatcher { patterns }
    }

    /// Returns true if the given workspace-relative path (file or dir) should be ignored.
    pub fn is_ignored(&self, rel: &Path, is_dir: bool) -> bool {
        let norm = rel.to_string_lossy().replace('\\', "/");
        let norm = norm.trim_start_matches("./");
        if norm.is_empty() {
            return false;
        }
        let file_name = rel.file_name().and_then(|n| n.to_str()).unwrap_or("");
        for raw in &self.patterns {
            let dir_only = raw.ends_with('/');
            let pat = raw.trim_end_matches('/').trim_start_matches('/');
            if pat.is_empty() {
                continue;
            }
            if dir_only {
                // Match directory itself or any file inside it
                if (is_dir && (glob_match(pat, norm) || glob_match(pat, file_name)))
                    || norm.split('/').any(|seg| glob_match(pat, seg))
                {
                    return true;
                }
            } else if pat.contains('/') {
                if glob_match(pat, norm) {
                    return true;
                }
            } else if glob_match(pat, file_name) || norm.split('/').any(|seg| glob_match(pat, seg)) {
                return true;
            }
        }
        false
    }
}

/// Simple glob matcher supporting `*` and `?` wildcards.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_idx, mut match_idx) = (None::<usize>, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub fn require_workspace_root(root: &Path) -> Result<PathBuf> {
    root.canonicalize()
        .map_err(|e| anyhow!("Workspace root '{}' is not accessible: {}", root.display(), e))
}
