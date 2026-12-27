//! Portable session export, import, and search.
use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt::Write as _;
use std::path::Path;
use uuid::Uuid;

use crate::provider::Role;
use crate::session::{Session, SessionEntry, SessionEvent, SessionStore, SessionSummary};
use crate::storage::{atomic_write, check_export_path, display_path, fence, read_text, write_json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ExportFormat {
    Json,
    #[value(alias = "md")]
    Markdown,
}

impl ExportFormat {
    pub fn infer(path: &Path) -> Self {
        match path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
            Some("json") => Self::Json,
            _ => Self::Markdown,
        }
    }

    pub fn parse(value: &str) -> Result<Self> {
        match value.to_ascii_lowercase().as_str() {
            "json" => Ok(Self::Json),
            "md" | "markdown" => Ok(Self::Markdown),
            other => bail!("Unknown export format '{}'; use json, markdown, or md", other),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionBundle {
    pub format: String,
    pub version: u32,
    pub exported_at: DateTime<Utc>,
    pub summary: SessionSummary,
    pub provider: Option<String>,
    pub entries: Vec<SessionEntry>,
}

impl SessionBundle {
    pub fn from_session(session: &Session) -> Self {
        Self {
            format: "veritas-session".into(),
            version: 1,
            exported_at: Utc::now(),
            summary: session.summary(),
            provider: session.provider(),
            entries: session.entries().to_vec(),
        }
    }

    pub fn validate(&self) -> Result<Uuid> {
        ensure!(self.format == "veritas-session", "Not a Veritas session bundle");
        ensure!(self.version == 1, "Unsupported session bundle version {}", self.version);
        let id = SessionStore::validate_entries(&self.entries)?;
        ensure!(self.summary.id == id, "Session summary ID does not match its entries");
        Ok(id)
    }
}

pub fn parse_id(id: &str) -> Result<Uuid> {
    Uuid::parse_str(id.trim()).with_context(|| format!("Invalid session ID '{}'; expected a UUID", id))
}

fn role_name(role: &Role) -> &'static str {
    match role {
        Role::System => "System",
        Role::User => "User",
        Role::Assistant => "Assistant",
        Role::Tool => "Tool",
    }
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn markdown(session: &Session) -> Result<String> {
    let summary = session.summary();
    let mut out = String::new();
    writeln!(out, "# {}\n", one_line(&summary.title))?;
    writeln!(out, "- **Session:** {}", summary.id)?;
    writeln!(out, "- **Provider:** {}", session.provider().unwrap_or_else(|| "not recorded".into()))?;
    writeln!(out, "- **Model:** {}", one_line(&summary.model))?;
    writeln!(out, "- **Created:** {}", summary.created_at.to_rfc3339())?;
    writeln!(out, "- **Updated:** {}", summary.updated_at.to_rfc3339())?;
    writeln!(out, "- **Status:** {}\n", if summary.closed { "closed" } else { "open" })?;

    for entry in session.entries() {
        let time = entry.timestamp.to_rfc3339();
        match &entry.event {
            SessionEvent::Created { model, .. } => {
                writeln!(out, "*{} — Session created with model {}*\n", time, one_line(model))?;
            }
            SessionEvent::Message { message } => {
                writeln!(out, "## {} — {}\n", role_name(&message.role), time)?;
                if entry.provider.is_some() || entry.model.is_some() {
                    writeln!(
                        out,
                        "*Provider: {} | Model: {}*\n",
                        one_line(entry.provider.as_deref().unwrap_or("not recorded")),
                        one_line(entry.model.as_deref().unwrap_or("not recorded"))
                    )?;
                }
                if message.role == Role::Tool {
                    if let Some(id) = &message.tool_call_id {
                        writeln!(out, "**Tool output for {}**\n", one_line(id))?;
                    }
                    let content = match serde_json::from_str::<Value>(&message.content) {
                        Ok(v) => serde_json::to_string_pretty(&v)?,
                        Err(_) => message.content.clone(),
                    };
                    let lang = if serde_json::from_str::<Value>(&message.content).is_ok() { "json" } else { "text" };
                    writeln!(out, "{}", fence(&content, lang))?;
                } else if !message.content.is_empty() {
                    writeln!(out, "{}\n", message.content)?;
                }
                for call in &message.tool_calls {
                    writeln!(out, "**Tool call: {}** ({})\n", one_line(&call.name), one_line(&call.id))?;
                    writeln!(out, "{}", fence(&serde_json::to_string_pretty(&call.arguments)?, "json"))?;
                }
            }
            SessionEvent::Edit { path, diff, .. } => {
                writeln!(out, "## File edit — {}\n", time)?;
                writeln!(out, "**File:** {}\n", one_line(path))?;
                writeln!(out, "{}", fence(diff, "diff"))?;
            }
            SessionEvent::ModelChanged { model } => {
                writeln!(out, "*{} — Model changed to {}*\n", time, one_line(model))?;
            }
            SessionEvent::ProviderChanged { provider, model } => {
                writeln!(out, "*{} — Provider changed to {} (model {})*\n", time, one_line(provider), one_line(model))?;
            }
            SessionEvent::Renamed { title } => {
                writeln!(out, "*{} — Renamed to {}*\n", time, one_line(title))?;
            }
            SessionEvent::Closed => {
                writeln!(out, "*{} — Session closed*\n", time)?;
            }
        }
    }
    Ok(out)
}

pub fn export_session(
    root: &Path,
    session: &Session,
    output: &Path,
    format: ExportFormat,
) -> Result<String> {
    check_export_path(root, output)?;
    match format {
        ExportFormat::Json => write_json(output, &SessionBundle::from_session(session), true)?,
        ExportFormat::Markdown => atomic_write(output, markdown(session)?.as_bytes(), true)?,
    }
    Ok(format!(
        "Saved session {} to {}",
        session.id(),
        display_path(output)
    ))
}

/// Accepts a portable bundle, a legacy JSON array of entries, or the original JSONL log.
pub fn read_session(input: &Path) -> Result<Vec<SessionEntry>> {
    let text = read_text(input)?;
    let entries: Vec<SessionEntry> = match serde_json::from_str::<Value>(&text) {
        Ok(value) if value.is_object() => {
            let bundle: SessionBundle = serde_json::from_value(value)
                .context("Invalid session bundle")?;
            bundle.validate()?;
            bundle.entries
        }
        Ok(value) if value.is_array() => {
            serde_json::from_value(value).context("Invalid session entries")?
        }
        Ok(_) => bail!("Unsupported session file"),
        Err(error) => {
            let is_jsonl = input.extension().and_then(|e| e.to_str()) == Some("jsonl");
            if !is_jsonl {
                return Err(error).context("Cannot import this file; use a JSON session saved or exported by Veritas IDE");
            }
            let mut entries = Vec::new();
            for (i, line) in text.lines().enumerate() {
                if !line.trim().is_empty() {
                    entries.push(serde_json::from_str(line).with_context(|| format!("Invalid session at line {}", i + 1))?);
                }
            }
            entries
        }
    };
    SessionStore::validate_entries(&entries)?;
    Ok(entries)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Conflict {
    /// Refuse to change an existing session.
    #[default]
    Error,
    /// Import under a newly generated ID.
    Copy,
    /// Replace the existing session.
    Overwrite,
}

pub fn import_session(
    root: &Path,
    input: &Path,
    new_id: Option<&str>,
    conflict: Conflict,
) -> Result<Session> {
    let entries = read_session(input)?;
    let store = SessionStore::for_workspace(root)?;
    let original = SessionStore::validate_entries(&entries)?;
    let mut id = match new_id {
        Some(id) => parse_id(id)?,
        None => original,
    };
    let exists = store.exists(id)?;
    if exists {
        match conflict {
            Conflict::Error => bail!(
                "Session {} already exists. Use --id <new UUID> or --new-id to import a copy, or --overwrite to replace it.",
                id
            ),
            Conflict::Copy => {
                ensure!(new_id.is_none(), "--new-id cannot be combined with --id");
                id = Uuid::new_v4();
            }
            Conflict::Overwrite => {
                // Preserve the replaced session in trash before overwriting.
                preserve_session(root, &store, id)?;
            }
        }
    }
    store.import_entries(&entries, id, exists && conflict == Conflict::Overwrite)
}

pub fn preserve_session(root: &Path, store: &SessionStore, id: Uuid) -> Result<()> {
    let session = store.resume(id)?;
    let path = crate::storage::data_path(root, &format!("trash/{}-{}.jsonl", id, Uuid::new_v4()))?;
    let data = std::fs::read(session.path())?;
    atomic_write(&path, &data, false)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SearchHit {
    pub id: Uuid,
    pub title: String,
    pub updated_at: DateTime<Utc>,
    pub matches: usize,
    pub snippet: String,
}

fn find_ci(text: &str, needle: &str) -> Option<usize> {
    // Return a character index so Unicode case changes cannot split characters.
    let chars: Vec<char> = text.chars().collect();
    let needle: Vec<char> = needle.to_lowercase().chars().collect();
    if needle.is_empty() {
        return None;
    }
    for start in 0..chars.len() {
        let mut folded = Vec::new();
        for c in chars.iter().skip(start) {
            folded.extend(c.to_lowercase());
            if folded.len() >= needle.len() {
                break;
            }
        }
        if folded.starts_with(&needle) {
            return Some(start);
        }
    }
    None
}

fn snippet(text: &str, at: usize, len: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let start = at.saturating_sub(50);
    let end = (at + len + 70).min(chars.len());
    let body: String = chars[start..end].iter().collect();
    format!(
        "{}{}{}",
        if start > 0 { "..." } else { "" },
        one_line(&body),
        if end < chars.len() { "..." } else { "" }
    )
}

pub fn search(store: &SessionStore, query: &str) -> Result<Vec<SearchHit>> {
    let query = query.trim();
    ensure!(!query.is_empty(), "Search query is empty");
    let lower = query.to_lowercase();
    let terms: Vec<String> = lower.split_whitespace().map(str::to_string).collect();
    let mut hits = Vec::new();
    for summary in store.list()? {
        let session = store.resume(summary.id)?;
        let mut texts = vec![summary.title.clone(), summary.model.clone()];
        for entry in session.entries() {
            match &entry.event {
                SessionEvent::Message { message } => {
                    texts.push(message.content.clone());
                    for call in &message.tool_calls {
                        texts.push(format!("{} {}", call.name, call.arguments));
                    }
                }
                SessionEvent::Edit { path, diff, .. } => texts.push(format!("{} {}", path, diff)),
                _ => {}
            }
            if let Some(provider) = &entry.provider {
                texts.push(provider.clone());
            }
        }
        let folded: Vec<String> = texts.iter().map(|t| t.to_lowercase()).collect();
        let exact = folded.iter().any(|t| t.contains(&lower));
        let all_terms = terms.iter().all(|term| folded.iter().any(|t| t.contains(term)));
        if !exact && !all_terms {
            continue;
        }
        let needle = if exact { lower.as_str() } else { terms[0].as_str() };
        let mut matches = 0;
        let mut found = None;
        for (text, low) in texts.iter().zip(&folded) {
            let count = low.matches(needle).count();
            matches += count;
            if count > 0 && found.is_none() {
                if let Some(at) = find_ci(text, needle) {
                    found = Some(snippet(text, at, needle.chars().count()));
                }
            }
        }
        // Prefer a conversation match over the title when both exist.
        for text in texts.iter().skip(2) {
            if let Some(at) = find_ci(text, needle) {
                found = Some(snippet(text, at, needle.chars().count()));
                break;
            }
        }
        hits.push(SearchHit {
            id: summary.id,
            title: summary.title,
            updated_at: summary.updated_at,
            matches: matches.max(1),
            snippet: found.unwrap_or_default(),
        });
    }
    Ok(hits)
}

pub fn format_search(hits: &[SearchHit]) -> String {
    if hits.is_empty() {
        return "No matching sessions.".into();
    }
    hits.iter()
        .map(|h| format!(
            "{}  {}  ({})  [{} match{}]\n  {}",
            h.id,
            one_line(&h.title),
            h.updated_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            h.matches,
            if h.matches == 1 { "" } else { "es" },
            h.snippet
        ))
        .collect::<Vec<_>>()
        .join("\n")
}

