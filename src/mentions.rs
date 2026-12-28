//! @-mention context parser for chat prompts and CLI (@file:<path>, @<path>, @folder:<path>, @git, @errors).
use anyhow::Result;
use std::path::Path;

use crate::runner;
use crate::workspace::Workspace;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedMention {
    pub token: String,
    pub label: String,
    pub content: String,
}

#[derive(Debug, Clone, Default)]
pub struct MentionResolution {
    pub mentions: Vec<ResolvedMention>,
    pub warnings: Vec<String>,
}

impl MentionResolution {
    pub fn is_empty(&self) -> bool {
        self.mentions.is_empty()
    }

    pub fn format_context(&self) -> String {
        if self.mentions.is_empty() {
            return String::new();
        }
        self.mentions
            .iter()
            .map(|m| format!("=== {} ===\n{}", m.label, m.content))
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

/// Parses and resolves @file:<path>, @folder:<path>, @git, @errors, and @<existing/path> mentions.
pub fn resolve_mentions(root: &Path, prompt: &str) -> Result<MentionResolution> {
    resolve_mentions_inner(root, prompt, None)
}

/// With Data Sharing ON, explicit mentions use the configured context budget.
/// Private direct-model mode retains its existing mention limits.
pub fn resolve_mentions_for_config(
    root: &Path,
    prompt: &str,
    cfg: &crate::config::AppConfig,
) -> Result<MentionResolution> {
    if cfg.privacy.data_sharing {
        resolve_mentions_inner(root, prompt, Some(cfg.context_budget().local))
    } else {
        resolve_mentions(root, prompt)
    }
}

fn resolve_mentions_inner(root: &Path, prompt: &str, budget: Option<usize>) -> Result<MentionResolution> {
    let ws = Workspace::new(root)?;
    let mut out = MentionResolution::default();
    let mut seen = std::collections::HashSet::new();

    for raw in prompt.split_whitespace() {
        let token = raw.trim_matches(|c: char| matches!(c, ',' | ';' | ')' | '(' | '"' | '\'' | '\x60'));
        if !token.starts_with('@') || token.len() < 2 {
            continue;
        }
        if !seen.insert(token.to_string()) {
            continue;
        }
        let body = &token[1..];

        if body.eq_ignore_ascii_case("git") {
            let status = runner::git_status(root).unwrap_or_else(|e| format!("git status unavailable: {}", e));
            let diff = runner::git_diff(root, false).unwrap_or_else(|e| format!("git diff unavailable: {}", e));
            let diff_cut: String = diff.chars().take(budget.unwrap_or(3500)).collect();
            out.mentions.push(ResolvedMention {
                token: token.to_string(),
                label: "@git (status & diff)".to_string(),
                content: format!("git status:\n{}\n\ngit diff:\n{}", status.trim(), diff_cut.trim()),
            });
            continue;
        }

        if body.eq_ignore_ascii_case("errors") {
            match runner::load_last_run(root)? {
                Some(last) => {
                    let combined = format!(
                        "Command: {}\nExit code: {}\nStdout:\n{}\nStderr:\n{}",
                        last.command,
                        last.exit_code,
                        last.stdout.chars().take(budget.map(|b| if b == usize::MAX { b } else { b / 2 }).unwrap_or(1800)).collect::<String>(),
                        last.stderr.chars().take(budget.map(|b| if b == usize::MAX { b } else { b / 2 }).unwrap_or(1800)).collect::<String>()
                    );
                    out.mentions.push(ResolvedMention {
                        token: token.to_string(),
                        label: "@errors (last /run output)".to_string(),
                        content: combined,
                    });
                }
                None => {
                    out.warnings.push("@errors: no previous /run output recorded yet.".to_string());
                }
            }
            continue;
        }

        if let Some(folder_rel) = body.strip_prefix("folder:") {
            let rel = folder_rel.trim_matches('/');
            match ws.resolve_safe_path(rel) {
                Ok(full) if full.is_dir() => {
                    let prefix = Path::new(rel);
                    let files: Vec<String> = ws
                        .list_files()?
                        .into_iter()
                        .filter(|p| rel.is_empty() || p.starts_with(prefix))
                        .map(|p| p.to_string_lossy().replace('\\', "/"))
                        .take(if budget == Some(usize::MAX) { usize::MAX } else { 100 })
                        .collect();
                    out.mentions.push(ResolvedMention {
                        token: token.to_string(),
                        label: format!("@folder:{}", rel),
                        content: if files.is_empty() {
                            "(no non-ignored files)".to_string()
                        } else {
                            files.join("\n")
                        },
                    });
                }
                Ok(_) => out.warnings.push(format!("{}: not a directory", token)),
                Err(e) => out.warnings.push(format!("{}: {}", token, e)),
            }
            continue;
        }

        let explicit_file = body.strip_prefix("file:");
        let candidate = explicit_file.unwrap_or(body);
        if candidate.is_empty() {
            continue;
        }
        if explicit_file.is_none() && !candidate.contains('/') && !candidate.contains('.') {
            continue;
        }
        match ws.resolve_safe_path(candidate) {
            Ok(full) if full.is_file() => {
                let rel_path = Path::new(candidate);
                if ws.is_ignored(rel_path, false) {
                    out.warnings.push(format!("{}: excluded by .veritasignore", token));
                } else {
                    let content = ws.read_numbered(candidate, Some(1), if budget.is_some() { None } else { Some(200) })?;
                    out.mentions.push(ResolvedMention {
                        token: token.to_string(),
                        label: format!("@file:{}", candidate),
                        content: content.chars().take(budget.unwrap_or(4000)).collect(),
                    });
                }
            }
            Ok(_) if explicit_file.is_some() => {
                out.warnings.push(format!("{}: file not found", token));
            }
            Err(e) if explicit_file.is_some() => {
                out.warnings.push(format!("{}: {}", token, e));
            }
            _ => {}
        }
    }

    Ok(out)
}
