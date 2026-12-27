//! Reusable local prompt templates.
use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::storage::{check_export_path, data_path, display_path, read_json, write_json};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Template {
    pub name: String,
    pub content: String,
    #[serde(default)]
    pub description: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TemplatePack {
    pub format: String,
    pub version: u32,
    pub exported_at: DateTime<Utc>,
    pub templates: Vec<Template>,
}

pub fn validate_name(name: &str) -> Result<()> {
    ensure!(!name.is_empty() && name.len() <= 80, "Template name must contain 1 to 80 characters");
    ensure!(
        name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
        "Template names may contain only letters, numbers, '-' and '_'"
    );
    let upper = name.to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&upper.as_str())
        || ((upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.len() == 4
            && upper.as_bytes()[3].is_ascii_digit());
    ensure!(!reserved, "Template name '{}' is reserved", name);
    Ok(())
}

pub struct TemplateStore {
    root: PathBuf,
}

impl TemplateStore {
    pub fn new(root: &Path) -> Result<Self> {
        Ok(Self { root: root.canonicalize()? })
    }

    pub fn path(&self, name: &str) -> Result<PathBuf> {
        validate_name(name)?;
        // Lowercase filenames keep names consistent on Windows and Unix.
        data_path(&self.root, &format!("templates/{}.json", name.to_ascii_lowercase()))
    }

    pub fn list(&self) -> Result<Vec<Template>> {
        let dir = data_path(&self.root, "templates")?;
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for item in fs::read_dir(dir)? {
            let item = item?;
            if item.path().extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            ensure!(!item.file_type()?.is_symlink(), "Template file must not be a symbolic link");
            let template: Template = read_json(&item.path())?;
            validate_name(&template.name)?;
            out.push(template);
        }
        out.sort_by_key(|t| t.name.to_ascii_lowercase());
        Ok(out)
    }

    pub fn get(&self, name: &str) -> Result<Template> {
        let path = self.path(name)?;
        ensure!(path.is_file(), "Template '{}' not found", name);
        read_json(&path)
    }

    pub fn exists(&self, name: &str) -> Result<bool> {
        Ok(self.path(name)?.try_exists()?)
    }

    pub fn save(&self, name: &str, content: &str, description: Option<&str>) -> Result<Template> {
        ensure!(!content.trim().is_empty(), "Template content cannot be empty");
        let path = self.path(name)?;
        let now = Utc::now();
        let previous = if path.exists() { Some(self.get(name)?) } else { None };
        let template = Template {
            name: name.to_string(),
            content: content.to_string(),
            description: description.map(str::to_string)
                .or_else(|| previous.as_ref().map(|p| p.description.clone()))
                .unwrap_or_default(),
            created_at: previous.as_ref().map(|p| p.created_at).unwrap_or(now),
            updated_at: now,
        };
        write_json(&path, &template, true)?;
        Ok(template)
    }

    pub fn put(&self, template: &Template, overwrite: bool) -> Result<()> {
        validate_name(&template.name)?;
        ensure!(!template.content.trim().is_empty(), "Template '{}' is empty", template.name);
        write_json(&self.path(&template.name)?, template, overwrite)
    }

    pub fn delete(&self, name: &str) -> Result<()> {
        let path = self.path(name)?;
        ensure!(path.is_file(), "Template '{}' not found", name);
        fs::remove_file(path)?;
        Ok(())
    }

    pub fn render(&self, name: &str, variables: &BTreeMap<String, String>) -> Result<String> {
        let template = self.get(name)?;
        render(&template.content, variables)
    }

    pub fn export(&self, output: &Path, name: Option<&str>) -> Result<String> {
        check_export_path(&self.root, output)?;
        let templates = match name {
            Some(name) => vec![self.get(name)?],
            None => self.list()?,
        };
        let count = templates.len();
        write_json(output, &TemplatePack {
            format: "veritas-templates".into(),
            version: 1,
            exported_at: Utc::now(),
            templates,
        }, true)?;
        Ok(format!("Exported {} template(s) to {}", count, display_path(output)))
    }

    pub fn plan_import(&self, templates: &[Template], overwrite: bool) -> Result<()> {
        let mut seen = BTreeSet::new();
        let mut conflicts = Vec::new();
        for t in templates {
            validate_name(&t.name)?;
            ensure!(!t.content.trim().is_empty(), "Template '{}' is empty", t.name);
            ensure!(seen.insert(t.name.to_ascii_lowercase()), "Duplicate template '{}' in import", t.name);
            if self.exists(&t.name)? && self.get(&t.name)? != *t && !overwrite {
                conflicts.push(t.name.clone());
            }
        }
        if !conflicts.is_empty() {
            bail!(
                "Templates already exist: {}. Nothing was imported. Use --overwrite to replace them.",
                conflicts.join(", ")
            );
        }
        Ok(())
    }

    pub fn import(&self, input: &Path, overwrite: bool) -> Result<String> {
        let pack: TemplatePack = read_json(input).context("Invalid template pack")?;
        ensure!(pack.format == "veritas-templates", "Not a Veritas template pack");
        ensure!(pack.version == 1, "Unsupported template pack version {}", pack.version);
        self.plan_import(&pack.templates, overwrite)?;
        let mut transaction = crate::bundle::Transaction::new();
        let result = (|| -> Result<()> {
            for t in &pack.templates {
                transaction.track(&self.path(&t.name)?)?;
                self.put(t, true)?;
            }
            Ok(())
        })();
        transaction.finish(result)?;
        Ok(format!("Imported {} template(s)", pack.templates.len()))
    }

    pub fn format_list(&self) -> Result<String> {
        let list = self.list()?;
        if list.is_empty() {
            return Ok("No templates saved.".into());
        }
        Ok(list.iter().map(|t| {
            let preview = if t.description.is_empty() {
                t.content.lines().next().unwrap_or("").chars().take(80).collect::<String>()
            } else {
                t.description.clone()
            };
            format!("{}  {}", t.name, preview)
        }).collect::<Vec<_>>().join("\n"))
    }
}

pub fn render(content: &str, variables: &BTreeMap<String, String>) -> Result<String> {
    let mut out = String::new();
    let mut rest = content;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return Ok(out);
        };
        let key = after[..end].trim();
        match variables.get(key) {
            Some(value) => out.push_str(value),
            None => bail!("Missing template variable '{}'", key),
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

pub fn parse_variables(values: &[String]) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for value in values {
        let (key, val) = value.split_once('=')
            .with_context(|| format!("Expected key=value, got '{}'", value))?;
        ensure!(!key.trim().is_empty(), "Template variable name is empty");
        map.insert(key.trim().to_string(), val.to_string());
    }
    Ok(map)
}
