//! Persistent undo history for workspace file writes.
use anyhow::{anyhow, bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use uuid::Uuid;

use crate::agent::checked_path;
use crate::storage::{data_path, display_path, read_json, write_json};

static LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Backup {
    pub id: String,
    pub sequence: u64,
    pub timestamp: DateTime<Utc>,
    /// Workspace-relative path with forward slashes.
    pub path: String,
    /// Previous bytes; None means the file did not exist.
    pub before: Option<Vec<u8>>,
    pub after: Vec<u8>,
    pub undone: bool,
}

fn normalized(root: &Path, full: &Path) -> Result<String> {
    let rel = full.strip_prefix(root).context("Path is outside the workspace")?;
    let mut parts = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(p) => parts.push(
                p.to_str().ok_or_else(|| anyhow!("File path is not valid Unicode"))?.to_string()
            ),
            Component::CurDir => {}
            _ => bail!("Invalid workspace path"),
        }
    }
    ensure!(!parts.is_empty(), "A file path is required");
    Ok(parts.join("/"))
}

fn target(root: &Path, rel: &str) -> Result<PathBuf> {
    let full = checked_path(root, rel)?;
    let normal = normalized(root, &full)?;
    let first = normal.split('/').next().unwrap_or("");
    ensure!(!first.eq_ignore_ascii_case(".veritas"), "Cannot undo changes to internal Veritas data");
    Ok(full)
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("Failed to read {}", path.display())),
    }
}

fn backup_file(root: &Path, id: &str) -> Result<PathBuf> {
    let parsed = Uuid::parse_str(id).context("Invalid backup ID")?;
    data_path(root, &format!("backups/{}.json", parsed))
}

/// All backups, newest first.
pub fn list(root: &Path) -> Result<Vec<Backup>> {
    let root = root.canonicalize()?;
    let dir = data_path(&root, "backups")?;
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut backups = Vec::new();
    for item in fs::read_dir(&dir)? {
        let item = item?;
        let path = item.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        ensure!(!item.file_type()?.is_symlink(), "Backup file must not be a symbolic link");
        let backup: Backup = read_json(&path)?;
        backups.push(backup);
    }
    backups.sort_by(|a, b| b.sequence.cmp(&a.sequence).then_with(|| b.timestamp.cmp(&a.timestamp)));
    Ok(backups)
}

/// Save a snapshot before changing a file. Returns None for internal metadata writes.
pub fn snapshot(root: &Path, full: &Path, after: &str) -> Result<Option<String>> {
    let root = root.canonicalize()?;
    let rel = normalized(&root, full)?;
    if rel.split('/').next().unwrap_or("").eq_ignore_ascii_case(".veritas") {
        return Ok(None);
    }
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let full = target(&root, &rel)?;
    let before = read_optional(&full)?;
    let sequence = list(&root)?.first().map(|b| b.sequence + 1).unwrap_or(1);
    let id = Uuid::new_v4().to_string();
    let backup = Backup {
        id: id.clone(),
        sequence,
        timestamp: Utc::now(),
        path: rel,
        before,
        after: after.as_bytes().to_vec(),
        undone: false,
    };
    write_json(&backup_file(&root, &id)?, &backup, false)
        .context("Could not save a backup; the file was not changed")?;
    Ok(Some(id))
}

pub fn discard(root: &Path, id: &str) -> Result<()> {
    let path = backup_file(&root.canonicalize()?, id)?;
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

pub fn undo(root: &Path, selection: Option<&str>, force: bool) -> Result<String> {
    let root = root.canonicalize()?;
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let backups = list(&root)?;
    let mut backup = match selection {
        None | Some("last") => match backups.into_iter().find(|b| !b.undone) {
            Some(b) => b,
            None => return Ok("Nothing to undo.".into()),
        },
        Some(id) => {
            let exact: Vec<&Backup> = backups.iter().filter(|b| b.id == id).collect();
            let matches: Vec<&Backup> = if !exact.is_empty() {
                exact
            } else {
                ensure!(id.len() >= 4, "Unknown backup ID '{}'", id);
                backups.iter().filter(|b| b.id.starts_with(id)).collect()
            };
            ensure!(!matches.is_empty(), "Unknown backup ID '{}'", id);
            ensure!(matches.len() == 1, "Backup ID prefix '{}' is ambiguous", id);
            matches[0].clone()
        }
    };
    ensure!(!backup.undone, "Backup {} has already been undone", backup.id);
    let full = target(&root, &backup.path)?;
    let current = read_optional(&full)?;
    if current.as_deref() != Some(backup.after.as_slice()) && !force {
        bail!(
            "{} changed after backup {} was written. Undo newer edits first, or use --force to overwrite the current content.",
            display_path(&full),
            backup.id
        );
    }

    // If forcing, preserve the current content so a forced rollback is itself recoverable.
    if force && current.as_deref() != Some(backup.after.as_slice()) {
        let dir = data_path(&root, "trash")?;
        if let Some(data) = &current {
            let saved = dir.join(format!("forced-undo-{}.bin", Uuid::new_v4()));
            crate::storage::atomic_write(&saved, data, false)?;
        }
    }

    match &backup.before {
        Some(before) => {
            let permissions = fs::metadata(&full).ok().map(|m| m.permissions());
            crate::storage::atomic_write(&full, before, true)?;
            if let Some(p) = permissions {
                fs::set_permissions(&full, p)?;
            }
        }
        None => {
            if full.exists() {
                fs::remove_file(&full)?;
            }
        }
    }
    backup.undone = true;
    write_json(&backup_file(&root, &backup.id)?, &backup, true)?;
    Ok(match backup.before {
        Some(_) => format!("Restored {} (backup {}).", display_path(&full), backup.id),
        None => format!("Removed newly created file {} (backup {}).", display_path(&full), backup.id),
    })
}

pub fn format_list(root: &Path) -> Result<String> {
    let backups = list(root)?;
    if backups.is_empty() {
        return Ok("No file backups.".into());
    }
    let mut lines = vec!["Backup ID                             Time                      State    File".to_string()];
    for b in backups {
        lines.push(format!(
            "{}  {}  {}  {}{}",
            b.id,
            b.timestamp.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            if b.undone { "undone  " } else { "available" },
            b.path,
            if b.before.is_none() { " (new file)" } else { "" }
        ));
    }
    Ok(lines.join("\n"))
}

/// Roll back a write whose session record failed, without leaving an extra undo entry.
pub fn rollback_unrecorded(root: &Path, path: &str, before: Option<&str>) -> Result<()> {
    let root = root.canonicalize()?;
    let full = checked_path(&root, path)?;
    let rel = normalized(&root, &full)?;
    match before {
        Some(previous) => crate::storage::atomic_write(&full, previous.as_bytes(), true)?,
        None => {
            if full.exists() {
                fs::remove_file(&full)?;
            }
        }
    }
    if let Some(latest) = list(&root)?.into_iter().find(|b| !b.undone && b.path == rel) {
        discard(&root, &latest.id)?;
    }
    Ok(())
}
