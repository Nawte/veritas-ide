//! Full local backup and restore.
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

use crate::portable::{preserve_session, SessionBundle};
use crate::session::SessionStore;
use crate::storage::{atomic_write, check_export_path, display_path, read_json, write_json};
use crate::templates::{Template, TemplateStore};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FullBundle {
    pub format: String,
    pub version: u32,
    pub exported_at: DateTime<Utc>,
    pub config: Value,
    pub sessions: Vec<SessionBundle>,
    pub templates: Vec<Template>,
}

/// Records original file contents and restores them if a multi-file import fails.
pub struct Transaction {
    files: Vec<(PathBuf, Option<Vec<u8>>)>,
}

impl Transaction {
    pub fn new() -> Self {
        Self { files: Vec::new() }
    }

    pub fn track(&mut self, path: &Path) -> Result<()> {
        if self.files.iter().any(|(p, _)| p == path) {
            return Ok(());
        }
        let data = match fs::read(path) {
            Ok(data) => Some(data),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        self.files.push((path.to_path_buf(), data));
        Ok(())
    }

    pub fn finish(self, result: Result<()>) -> Result<()> {
        if let Err(mut error) = result {
            for (path, data) in self.files.iter().rev() {
                let restored = match data {
                    Some(data) => atomic_write(path, data, true),
                    None => match fs::remove_file(path) {
                        Ok(()) => Ok(()),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                        Err(e) => Err(e.into()),
                    },
                };
                if let Err(e) = restored {
                    error = error.context(format!("Also failed to restore {}: {}", path.display(), e));
                }
            }
            return Err(error);
        }
        Ok(())
    }
}

pub fn export_all(root: &Path, config_path: &Path, output: &Path) -> Result<String> {
    check_export_path(root, output)?;
    ensure!(
        crate::storage::absolute(config_path)? != crate::storage::absolute(output)?,
        "Export output must differ from the active configuration"
    );
    let store = SessionStore::for_workspace(root)?;
    let mut sessions = Vec::new();
    for summary in store.list()? {
        sessions.push(SessionBundle::from_session(&store.resume(summary.id)?));
    }
    let bundle = FullBundle {
        format: "veritas-backup".into(),
        version: 1,
        exported_at: Utc::now(),
        config: crate::settings::to_value(&crate::settings::load_stored(config_path)?, false)?,
        sessions,
        templates: TemplateStore::new(root)?.list()?,
    };
    write_json(output, &bundle, true)?;
    Ok(format!(
        "Exported {} session(s), {} template(s), and redacted configuration to {}",
        bundle.sessions.len(),
        bundle.templates.len(),
        display_path(output)
    ))
}

pub fn import_all(root: &Path, config_path: &Path, input: &Path, overwrite: bool) -> Result<String> {
    let bundle: FullBundle = read_json(input).context("Invalid full backup")?;
    ensure!(bundle.format == "veritas-backup", "Not a Veritas full backup");
    ensure!(bundle.version == 1, "Unsupported backup version {}", bundle.version);

    let store = SessionStore::for_workspace(root)?;
    let templates = TemplateStore::new(root)?;
    let current_config = crate::settings::load_stored(config_path)?;
    let config = crate::settings::prepare_import(&current_config, bundle.config.clone(), !overwrite)?;

    let mut seen = HashSet::new();
    let mut planned = Vec::new();
    let mut skipped = 0;
    let mut copied = 0;
    for session in &bundle.sessions {
        let original = session.validate()?;
        ensure!(seen.insert(original), "Backup contains duplicate session {}", original);
        if store.exists(original)? {
            let existing = store.resume(original)?;
            if existing.entries() == session.entries.as_slice() {
                skipped += 1;
                continue;
            }
            if overwrite {
                planned.push((original, true, session));
            } else {
                let mut id = Uuid::new_v4();
                while store.exists(id)? || seen.contains(&id) {
                    id = Uuid::new_v4();
                }
                seen.insert(id);
                copied += 1;
                planned.push((id, false, session));
            }
        } else {
            planned.push((original, false, session));
        }
    }
    templates.plan_import(&bundle.templates, overwrite)?;

    let mut tx = Transaction::new();
    let result = (|| -> Result<()> {
        for (id, replace, session) in &planned {
            let path = store.directory().join(format!("{}.jsonl", id));
            tx.track(&path)?;
            if *replace {
                preserve_session(root, &store, *id)?;
            }
            store.import_entries(&session.entries, *id, *replace)?;
        }
        for template in &bundle.templates {
            tx.track(&templates.path(&template.name)?)?;
            templates.put(template, true)?;
        }
        tx.track(config_path)?;
        crate::settings::save(config_path, &config)?;
        Ok(())
    })();
    tx.finish(result)?;
    Ok(format!(
        "Imported {} session(s) ({} saved as copies, {} identical skipped), {} template(s), and configuration from {}",
        planned.len(),
        copied,
        skipped,
        bundle.templates.len(),
        display_path(input)
    ))
}
