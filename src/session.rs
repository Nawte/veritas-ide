use anyhow::{anyhow, bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

use crate::provider::Message;
use crate::workspace::Workspace;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEvent {
    Created {
        title: String,
        model: String,
    },
    Message {
        message: Message,
    },
    Edit {
        path: String,
        before: Option<String>,
        after: String,
        diff: String,
    },
    ModelChanged {
        model: String,
    },
    Renamed {
        title: String,
    },
    ProviderChanged {
        provider: String,
        model: String,
    },
    Closed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionEntry {
    pub id: Uuid,
    pub session_id: Uuid,
    pub sequence: u64,
    pub timestamp: DateTime<Utc>,
    pub event: SessionEvent,
    /// Provider active when this message was recorded, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Model active when this message was recorded, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditRecord {
    pub entry_id: Uuid,
    pub timestamp: DateTime<Utc>,
    pub path: String,
    pub before: Option<String>,
    pub after: String,
    pub diff: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: Uuid,
    pub title: String,
    pub model: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub closed: bool,
}

#[derive(Debug, Clone)]
pub struct SessionStore {
    directory: PathBuf,
}

impl SessionStore {
    pub fn new(directory: impl AsRef<Path>) -> Result<Self> {
        let directory = directory.as_ref().to_path_buf();
        fs::create_dir_all(&directory)
            .with_context(|| format!("Failed to create session directory {}", directory.display()))?;
        Ok(Self { directory })
    }

    pub fn for_workspace(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().canonicalize()?;
        let directory = crate::agent::checked_path(&root, ".veritas/sessions")?;
        Self::new(directory)
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    fn path(&self, id: Uuid) -> Result<PathBuf> {
        let path = self.directory.join(format!("{}.jsonl", id));
        if let Ok(meta) = fs::symlink_metadata(&path) {
            ensure!(!meta.file_type().is_symlink(), "Session file must not be a symbolic link");
        }
        Ok(path)
    }

    pub fn create(&self, title: &str, model: &str) -> Result<Session> {
        let id = Uuid::new_v4();
        let path = self.path(id)?;
        let entry = SessionEntry {
            id: Uuid::new_v4(),
            session_id: id,
            sequence: 0,
            timestamp: Utc::now(),
            event: SessionEvent::Created {
                title: title.to_string(),
                model: model.to_string(),
            },
            provider: None,
            model: None,
        };
        let mut file = OpenOptions::new().write(true).create_new(true).open(&path)?;
        write_entry(&mut file, &entry)?;
        Ok(Session {
            path,
            id,
            entries: vec![entry],
            recovered_truncated_tail: false,
            active_provider: None,
        })
    }

    pub fn resume(&self, id: Uuid) -> Result<Session> {
        let path = self.path(id)?;
        let (entries, recovered) = read_entries(&path, id)?;
        if recovered {
            let file = OpenOptions::new().read(true).write(true).open(&path)?;
            let data = fs::read(&path)?;
            let valid_len = data.iter().rposition(|b| *b == b'\n').map(|i| i + 1).unwrap_or(0);
            file.set_len(valid_len as u64)?;
            file.sync_all()?;
        }
        Ok(Session {
            path,
            id,
            entries,
            recovered_truncated_tail: recovered,
            active_provider: None,
        })
    }

    pub fn resume_str(&self, id: &str) -> Result<Session> {
        let id = Uuid::parse_str(id.trim()).context("Invalid session ID")?;
        self.resume(id)
    }

    pub fn list(&self) -> Result<Vec<SessionSummary>> {
        let mut sessions = Vec::new();
        for item in fs::read_dir(&self.directory)? {
            let item = item?;
            let path = item.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| Uuid::parse_str(s).ok())
            else {
                continue;
            };
            let path = self.path(id)?;
            let (entries, _) = read_entries(&path, id)?;
            let session = Session {
                path,
                id,
                entries,
                recovered_truncated_tail: false,
                active_provider: None,
            };
            sessions.push(session.summary());
        }
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
        Ok(sessions)
    }

    pub fn resume_latest(&self) -> Result<Option<Session>> {
        match self.list()?.first() {
            Some(summary) => Ok(Some(self.resume(summary.id)?)),
            None => Ok(None),
        }
    }
}

fn write_entry(file: &mut File, entry: &SessionEntry) -> Result<()> {
    let mut data = serde_json::to_vec(entry)?;
    data.push(b'\n');
    file.write_all(&data)?;
    file.sync_data()?;
    Ok(())
}

fn read_entries(path: &Path, id: Uuid) -> Result<(Vec<SessionEntry>, bool)> {
    let file = File::open(path).with_context(|| format!("Failed to open session {}", id))?;
    let mut reader = BufReader::new(file);
    let mut entries: Vec<SessionEntry> = Vec::new();
    let mut line = Vec::new();
    let mut number = 0;
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        number += 1;
        let terminated = line.last() == Some(&b'\n');
        let content = if terminated { &line[..line.len() - 1] } else { &line[..] };
        if content.iter().all(|b| b.is_ascii_whitespace()) {
            if terminated {
                continue;
            }
            bail!("Session {} has an unterminated empty line {}", id, number);
        }
        let entry: SessionEntry = match serde_json::from_slice(content) {
            Ok(entry) => entry,
            Err(_) if !terminated && !entries.is_empty() => return Ok((entries, true)),
            Err(e) => {
                return Err(e).with_context(|| format!("Invalid session {} at line {}", id, number));
            }
        };
        ensure!(terminated, "Session {} has an unterminated final entry at line {}; repair is required", id, number);
        ensure!(entry.session_id == id, "Session ID mismatch at line {}", number);
        ensure!(
            entry.sequence == entries.len() as u64,
            "Unexpected sequence number in session {} at line {}",
            id,
            number
        );
        if entries.is_empty() {
            ensure!(
                matches!(entry.event, SessionEvent::Created { .. }),
                "Session {} does not start with a creation event",
                id
            );
        } else {
            ensure!(
                !matches!(entry.event, SessionEvent::Created { .. }),
                "Duplicate creation event in session {}",
                id
            );
        }
        entries.push(entry);
    }
    ensure!(!entries.is_empty(), "Session {} is empty", id);
    Ok((entries, false))
}

#[derive(Debug, Clone)]
pub struct Session {
    path: PathBuf,
    id: Uuid,
    entries: Vec<SessionEntry>,
    recovered_truncated_tail: bool,
    active_provider: Option<String>,
}

impl Session {
    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn entries(&self) -> &[SessionEntry] {
        &self.entries
    }

    pub fn recovered_truncated_tail(&self) -> bool {
        self.recovered_truncated_tail
    }

    pub fn summary(&self) -> SessionSummary {
        let first = &self.entries[0];
        let (mut title, mut model) = match &first.event {
            SessionEvent::Created { title, model } => (title.clone(), model.clone()),
            _ => (String::new(), String::new()),
        };
        for entry in &self.entries {
            match &entry.event {
                SessionEvent::ModelChanged { model: changed }
                | SessionEvent::ProviderChanged { model: changed, .. } => model = changed.clone(),
                SessionEvent::Renamed { title: renamed } => title = renamed.clone(),
                _ => {}
            }
        }
        let last = self.entries.last().unwrap_or(first);
        SessionSummary {
            id: self.id,
            title,
            model,
            created_at: first.timestamp,
            updated_at: last.timestamp,
            closed: matches!(last.event, SessionEvent::Closed),
        }
    }

    pub fn messages(&self) -> Vec<Message> {
        self.entries
            .iter()
            .filter_map(|entry| match &entry.event {
                SessionEvent::Message { message } => Some(message.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn edits(&self) -> Vec<EditRecord> {
        self.entries
            .iter()
            .filter_map(|entry| match &entry.event {
                SessionEvent::Edit { path, before, after, diff } => Some(EditRecord {
                    entry_id: entry.id,
                    timestamp: entry.timestamp,
                    path: path.clone(),
                    before: before.clone(),
                    after: after.clone(),
                    diff: diff.clone(),
                }),
                _ => None,
            })
            .collect()
    }

    fn append(&mut self, event: SessionEvent) -> Result<()> {
        let (current, truncated) = read_entries(&self.path, self.id)?;
        ensure!(!truncated, "Session has a truncated tail; resume the session before writing");
        ensure!(
            current == self.entries,
            "Session was changed by another writer; resume it before writing"
        );
        let entry = SessionEntry {
            id: Uuid::new_v4(),
            session_id: self.id,
            sequence: self.entries.len() as u64,
            timestamp: Utc::now(),
            event,
            provider: None,
            model: None,
        };
        let mut entry = entry;
        if matches!(entry.event, SessionEvent::Message { .. }) {
            if let Some(provider) = &self.active_provider {
                entry.provider = Some(provider.clone());
                entry.model = Some(self.summary().model);
            }
        }
        let mut file = OpenOptions::new().append(true).open(&self.path)?;
        let original_len = file.metadata()?.len();
        if let Err(error) = write_entry(&mut file, &entry) {
            if let Ok(rollback) = OpenOptions::new().write(true).open(&self.path) {
                let _ = rollback.set_len(original_len);
            }
            return Err(error);
        }
        self.entries.push(entry);
        Ok(())
    }

    pub fn append_message(&mut self, message: Message) -> Result<()> {
        self.append(SessionEvent::Message { message })
    }

    pub fn record_edit(&mut self, path: &str, before: Option<String>, after: String) -> Result<()> {
        let diff = Workspace::unified_diff(before.as_deref().unwrap_or(""), &after, path);
        self.append(SessionEvent::Edit {
            path: path.to_string(),
            before,
            after,
            diff,
        })
    }

    pub fn set_model(&mut self, model: &str) -> Result<()> {
        ensure!(!model.trim().is_empty(), "Model name is empty");
        self.append(SessionEvent::ModelChanged { model: model.to_string() })
    }

    pub fn close(&mut self) -> Result<()> {
        if self.summary().closed {
            return Ok(());
        }
        self.append(SessionEvent::Closed)
    }

    pub fn apply_edit(&mut self, root: &Path, path: &str, content: &str) -> Result<()> {
        let root = root.canonicalize()?;
        let full = crate::agent::checked_path(&root, path)?;
        ensure!(full != root, "A file path is required");
        let before = match fs::read_to_string(&full) {
            Ok(s) => Some(s),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let workspace = Workspace::new(&root)?;
        let backup = full.with_extension("bak");
        let backup_rel = backup
            .strip_prefix(&root)
            .map_err(|_| anyhow!("Backup path is outside the workspace"))?;
        crate::agent::checked_path(&root, &backup_rel.to_string_lossy())?;
        workspace.write_atomic_with_backup(path, content)?;
        if let Err(error) = self.record_edit(path, before.clone(), content.to_string()) {
            let rollback = crate::undo::rollback_unrecorded(&root, path, before.as_deref());
            if let Err(rollback_error) = rollback {
                return Err(error.context(format!("Also failed to roll back file: {}", rollback_error)));
            }
            return Err(error);
        }
        Ok(())
    }

    /// Runs an agent using the saved conversation and persists the new turn.
    pub async fn run_agent(
        &mut self,
        agent: &mut crate::agent::Agent,
        prompt: &str,
    ) -> Result<crate::agent::AgentResult> {
        let history = self.messages();
        agent.take_edits();
        let result = agent.run_with_history(prompt, history.clone()).await;
        let edits = agent.take_edits();
        match result {
            Ok(result) => {
                let skip = 1 + history
                    .iter()
                    .filter(|m| m.role != crate::provider::Role::System)
                    .count();
                for message in result.messages.iter().skip(skip) {
                    self.append_message(message.clone())?;
                }
                for edit in edits {
                    self.record_edit(&edit.path, edit.before, edit.after)?;
                }
                Ok(result)
            }
            Err(error) => {
                for edit in edits {
                    self.record_edit(&edit.path, edit.before, edit.after)?;
                }
                Err(error)
            }
        }
    }
}

pub async fn run_from_cli() -> Result<bool> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // Accept global options before the sessions command as well as after it.
    let mut start = 0;
    let mut leading = Vec::new();
    while start < args.len() {
        match args[start].as_str() {
            "--workspace" | "-w" => {
                let value = args.get(start + 1).ok_or_else(|| anyhow!("--workspace requires a path"))?;
                leading.extend(["--workspace".to_string(), value.clone()]);
                start += 2;
            }
            "--frontier" => start += 1,
            a if a.starts_with("--workspace=") => {
                leading.extend(["--workspace".to_string(), a["--workspace=".len()..].to_string()]);
                start += 1;
            }
            _ => break,
        }
    }
    if start > 0 {
        if args.get(start).map(String::as_str) != Some("sessions") {
            return Ok(false);
        }
        let mut normalized = args[start..].to_vec();
        normalized.extend(leading);
        args = normalized;
    }
    if args.first().map(String::as_str) != Some("sessions") {
        return Ok(false);
    }
    let mut root = PathBuf::from(".");
    let mut positional = Vec::new();
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--workspace" {
            i += 1;
            root = PathBuf::from(args.get(i).ok_or_else(|| anyhow!("--workspace requires a path"))?);
        } else {
            positional.push(args[i].clone());
        }
        i += 1;
    }
    let store = SessionStore::for_workspace(&root)?;
    match positional.as_slice() {
        [] => println!("{}", serde_json::to_string_pretty(&store.list()?)?),
        [action] if action == "list" => {
            println!("{}", serde_json::to_string_pretty(&store.list()?)?);
        }
        [action] if action == "new" => {
            let session = store.create("New session", &crate::config::LocalModelConfig::default().model)?;
            println!("{}", serde_json::to_string_pretty(&session.summary())?);
        }
        [action, id] if action == "show" => {
            let session = store.resume_str(id)?;
            println!("{}", serde_json::to_string_pretty(session.entries())?);
        }
        [action, id, prompt] if action == "resume" => {
            let mut session = store.resume_str(id)?;
            let mut config = crate::settings::load_runtime(&root)?;
            config.apply_env_overrides();
            config.local.model = session.summary().model;
            session.set_active_provider("local");
            let provider = std::sync::Arc::new(crate::provider::local::LocalOpenAiProvider::new(&config.local));
            let agent_config = crate::agent::AgentConfig {
                model: config.local.model.clone(),
                provider_timeout: std::time::Duration::from_secs(config.local.timeout_secs.max(1)),
                ..crate::agent::AgentConfig::default()
            };
            let mut agent = crate::agent::Agent::new(provider, &root, agent_config)?;
            let result = session.run_agent(&mut agent, prompt).await?;
            if result.stop_reason == crate::agent::StopReason::MaxTurns {
                bail!("Agent stopped after reaching the turn limit");
            }
            println!("{}", result.final_response);
        }
        _ => bail!("Usage: veritas-ide sessions [list|new|show ID|resume ID \"prompt\"] [--workspace PATH]"),
    }
    Ok(true)
}

impl SessionStore {
    pub fn exists(&self, id: Uuid) -> Result<bool> {
        Ok(self.path(id)?.try_exists()?)
    }

    pub fn validate_entries(entries: &[SessionEntry]) -> Result<Uuid> {
        let first = entries.first().ok_or_else(|| anyhow!("Imported session is empty"))?;
        let id = first.session_id;
        let mut seen = std::collections::HashSet::new();
        for (index, entry) in entries.iter().enumerate() {
            ensure!(entry.session_id == id, "Session ID mismatch at entry {}", index + 1);
            ensure!(entry.sequence == index as u64, "Unexpected sequence number at entry {}", index + 1);
            ensure!(seen.insert(entry.id), "Duplicate entry ID at entry {}", index + 1);
            if index == 0 {
                ensure!(matches!(entry.event, SessionEvent::Created { .. }), "Session does not start with a creation event");
            } else {
                ensure!(!matches!(entry.event, SessionEvent::Created { .. }), "Duplicate creation event in session");
            }
        }
        Ok(id)
    }

    pub fn import_entries(&self, entries: &[SessionEntry], id: Uuid, overwrite: bool) -> Result<Session> {
        Self::validate_entries(entries)?;
        let path = self.path(id)?;
        let mut data = Vec::new();
        for entry in entries {
            let mut entry = entry.clone();
            entry.session_id = id;
            serde_json::to_writer(&mut data, &entry)?;
            data.push(b'\n');
        }
        crate::storage::atomic_write(&path, &data, overwrite)?;
        self.resume(id)
    }

    pub fn delete(&self, id: Uuid) -> Result<PathBuf> {
        let path = self.path(id)?;
        ensure!(path.is_file(), "Session {} not found", id);
        let parent = self.directory.parent().ok_or_else(|| anyhow!("Session directory has no parent"))?;
        let trash = parent.join("trash");
        if let Ok(meta) = fs::symlink_metadata(&trash) {
            ensure!(!meta.file_type().is_symlink(), "Trash directory must not be a symbolic link");
        }
        fs::create_dir_all(&trash)?;
        let destination = trash.join(format!("{}-{}.jsonl", id, Uuid::new_v4()));
        fs::rename(&path, &destination)?;
        Ok(destination)
    }
}

impl Session {
    pub fn provider(&self) -> Option<String> {
        self.entries.iter().rev().find_map(|entry| match &entry.event {
            SessionEvent::ProviderChanged { provider, .. } => Some(provider.clone()),
            _ => entry.provider.clone(),
        })
    }

    pub fn set_active_provider(&mut self, provider: &str) {
        self.active_provider = Some(provider.to_string());
    }

    pub fn change_provider(&mut self, provider: &str, model: &str) -> Result<()> {
        ensure!(!model.trim().is_empty(), "Model name is empty");
        self.append(SessionEvent::ProviderChanged {
            provider: provider.to_string(),
            model: model.to_string(),
        })?;
        self.active_provider = Some(provider.to_string());
        Ok(())
    }

    pub fn rename(&mut self, title: &str) -> Result<()> {
        let title = title.trim();
        ensure!(!title.is_empty(), "Session title cannot be empty");
        let closed = self.summary().closed;
        self.append(SessionEvent::Renamed { title: title.to_string() })?;
        if closed {
            self.append(SessionEvent::Closed)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::Role;

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("veritas_session_{}", Uuid::new_v4()));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn persists_and_resumes_messages_edits_and_model() {
        let temp = Temp::new();
        let store = SessionStore::for_workspace(&temp.0).unwrap();
        let mut session = store.create("Test", "model-a").unwrap();
        session.append_message(Message::user("line one\nline two")).unwrap();
        session.apply_edit(&temp.0, "a.txt", "first").unwrap();
        session.apply_edit(&temp.0, "a.txt", "second").unwrap();
        session.set_model("model-b").unwrap();
        session.close().unwrap();
        let id = session.id();

        let mut resumed = store.resume_str(&id.to_string()).unwrap();
        assert_eq!(resumed.entries(), session.entries());
        assert_eq!(resumed.messages(), vec![Message::user("line one\nline two")]);
        let edits = resumed.edits();
        assert_eq!(edits.len(), 2);
        assert_eq!(edits[0].before, None);
        assert_eq!(edits[1].before.as_deref(), Some("first"));
        assert!(edits[1].diff.contains("second"));
        assert_eq!(resumed.summary().model, "model-b");
        assert!(resumed.summary().closed);
        resumed.append_message(Message::assistant("continued", vec![])).unwrap();
        assert!(!resumed.summary().closed);
        let text = fs::read_to_string(resumed.path()).unwrap();
        assert_eq!(text.lines().count(), 7);
        for line in text.lines() {
            serde_json::from_str::<SessionEntry>(line).unwrap();
        }
    }

    #[test]
    fn lists_sessions_and_rejects_invalid_ids() {
        let temp = Temp::new();
        let store = SessionStore::new(&temp.0).unwrap();
        assert!(store.resume_latest().unwrap().is_none());
        let a = store.create("A", "m").unwrap();
        let b = store.create("B", "m").unwrap();
        assert_ne!(a.id(), b.id());
        assert_eq!(store.list().unwrap().len(), 2);
        assert!(store.resume_str("../outside").is_err());
        assert!(store.resume(Uuid::new_v4()).is_err());
    }

    #[test]
    fn recovers_interrupted_final_write_but_rejects_corruption() {
        let temp = Temp::new();
        let store = SessionStore::new(&temp.0).unwrap();
        let mut session = store.create("A", "m").unwrap();
        session.append_message(Message::user("saved")).unwrap();
        {
            let mut f = OpenOptions::new().append(true).open(session.path()).unwrap();
            f.write_all(b"{\"partial\":").unwrap();
        }
        let mut resumed = store.resume(session.id()).unwrap();
        assert!(resumed.recovered_truncated_tail());
        resumed.append_message(Message::user("after recovery")).unwrap();
        assert_eq!(store.resume(session.id()).unwrap().messages().len(), 2);

        let mut f = OpenOptions::new().append(true).open(session.path()).unwrap();
        f.write_all(b"not json\n").unwrap();
        drop(f);
        assert!(store.resume(session.id()).is_err());
    }

    #[test]
    fn stale_writer_does_not_overwrite_history_or_file() {
        let temp = Temp::new();
        let store = SessionStore::for_workspace(&temp.0).unwrap();
        let mut first = store.create("A", "m").unwrap();
        let mut stale = store.resume(first.id()).unwrap();
        first.append_message(Message::user("new")).unwrap();
        assert!(stale.append_message(Message::user("stale")).is_err());
        assert!(stale.apply_edit(&temp.0, "a.txt", "content").is_err());
        assert!(!temp.0.join("a.txt").exists());
        assert!(first.apply_edit(&temp.0, "../escape.txt", "x").is_err());
        assert_eq!(store.resume(first.id()).unwrap().messages().len(), 1);
    }

    struct Mock;
    #[async_trait::async_trait]
    impl crate::provider::AiProvider for Mock {
        fn name(&self) -> &str { "mock" }
        async fn complete(
            &self,
            req: &crate::provider::CompletionRequest,
        ) -> Result<crate::provider::CompletionResponse, crate::provider::ProviderError> {
            let users: Vec<_> = req.messages.iter()
                .filter(|m| m.role == Role::User)
                .map(|m| m.content.as_str())
                .collect();
            Ok(crate::provider::CompletionResponse {
                model: req.model.clone(),
                content: users.join("|"),
                tool_calls: vec![],
                usage: crate::provider::TokenUsage::default(),
                latency_ms: 0,
                finish_reason: None,
            })
        }
        async fn list_models(&self) -> Result<Vec<String>, crate::provider::ProviderError> {
            Ok(vec![])
        }
    }

    #[tokio::test]
    async fn resumed_agent_receives_previous_conversation() {
        let temp = Temp::new();
        let store = SessionStore::for_workspace(&temp.0).unwrap();
        let mut session = store.create("Chat", "m").unwrap();
        let mut agent = crate::agent::Agent::new(
            std::sync::Arc::new(Mock),
            &temp.0,
            crate::agent::AgentConfig::default(),
        ).unwrap();
        session.run_agent(&mut agent, "first").await.unwrap();
        let mut resumed = store.resume(session.id()).unwrap();
        let result = resumed.run_agent(&mut agent, "second").await.unwrap();
        assert_eq!(result.final_response, "first|second");
        assert_eq!(resumed.messages().len(), 4);
    }
}
