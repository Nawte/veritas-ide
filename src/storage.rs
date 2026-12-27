//! Shared local storage helpers for portable data.
use anyhow::{bail, ensure, Context, Result};
use serde::{de::DeserializeOwned, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const MAX_IMPORT_BYTES: u64 = 128 * 1024 * 1024;

pub fn data_path(root: &Path, relative: &str) -> Result<PathBuf> {
    let root = root.canonicalize()?;
    let rel = if relative.is_empty() {
        ".veritas".to_string()
    } else {
        format!(".veritas/{}", relative)
    };
    crate::agent::checked_path(&root, &rel)
}

pub fn read_text(path: &Path) -> Result<String> {
    let meta = fs::metadata(path).with_context(|| format!("Failed to open {}", path.display()))?;
    ensure!(meta.is_file(), "{} is not a file", path.display());
    ensure!(meta.len() <= MAX_IMPORT_BYTES, "{} is too large to import", path.display());
    let text = fs::read_to_string(path).with_context(|| format!("Failed to read {}", path.display()))?;
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let text = read_text(path)?;
    serde_json::from_str(&text).with_context(|| format!("Invalid JSON in {}", path.display()))
}

pub fn atomic_write(path: &Path, data: &[u8], overwrite: bool) -> Result<()> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)?;
    if let Ok(meta) = fs::symlink_metadata(path) {
        ensure!(!meta.file_type().is_symlink(), "Refusing to write through a symbolic link: {}", path.display());
        ensure!(overwrite, "File already exists: {}", path.display());
    }
    let temp = parent.join(format!(".veritas-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        if overwrite {
            fs::rename(&temp, path)?;
        } else {
            // create_new guarantees that a concurrent writer is never overwritten.
            match fs::hard_link(&temp, path) {
                Ok(()) => {
                    let _ = fs::remove_file(&temp);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    bail!("File already exists: {}", path.display());
                }
                Err(_) => {
                    let mut dest = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(path)
                        .with_context(|| format!("Cannot create {}", path.display()))?;
                    if let Err(e) = dest.write_all(data).and_then(|_| dest.sync_all()) {
                        drop(dest);
                        let _ = fs::remove_file(path);
                        return Err(e.into());
                    }
                }
            }
        }
        Ok(())
    })();
    let _ = fs::remove_file(&temp);
    result.with_context(|| format!("Failed to write {}", path.display()))
}

pub fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T, overwrite: bool) -> Result<()> {
    let mut data = serde_json::to_vec_pretty(value)?;
    data.push(b'\n');
    atomic_write(path, &data, overwrite)
}

/// Resolve a user-supplied absolute or relative path, even if the final file does not exist.
pub fn absolute(path: &Path) -> Result<PathBuf> {
    if path.exists() {
        return Ok(path.canonicalize()?);
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut missing = Vec::new();
    let mut current = abs.as_path();
    loop {
        if current.exists() {
            let mut out = current.canonicalize()?;
            for part in missing.iter().rev() {
                out.push(part);
            }
            return Ok(out);
        }
        match (current.file_name(), current.parent()) {
            (Some(name), Some(parent)) => {
                missing.push(name.to_os_string());
                current = parent;
            }
            _ => return Ok(abs),
        }
    }
}

fn same_or_inside(path: &Path, base: &Path) -> bool {
    if cfg!(windows) {
        let p = path.to_string_lossy().to_lowercase().replace('/', "\\");
        let b = base.to_string_lossy().to_lowercase().replace('/', "\\");
        p == b || p.starts_with(&(b.trim_end_matches('\\').to_string() + "\\"))
    } else {
        path.starts_with(base)
    }
}

/// Prevent exports from overwriting the IDE's live internal data or active configuration.
pub fn check_export_path(root: &Path, output: &Path) -> Result<()> {
    ensure!(!output.as_os_str().is_empty(), "Output path is empty");
    ensure!(
        !output.components().any(|c| matches!(c, std::path::Component::ParentDir)),
        "Export paths must not contain '..'"
    );
    let out = absolute(output)?;
    for internal in ["sessions", "templates", "backups", "trash", "config.toml"] {
        let base = absolute(&data_path(root, internal)?)?;
        ensure!(
            !same_or_inside(&out, &base),
            "Cannot export over internal Veritas data: {}",
            output.display()
        );
    }
    if let Some(cfg) = std::env::var_os("VERITAS_CONFIG").filter(|v| !v.is_empty()) {
        let cfg = absolute(Path::new(&cfg))?;
        ensure!(
            !same_or_inside(&out, &cfg),
            "Cannot export over the active configuration file: {}",
            output.display()
        );
    }
    Ok(())
}

pub fn display_path(path: &Path) -> String {
    let abs = absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let text = abs.to_string_lossy().to_string();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{}", rest)
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        text
    }
}

pub fn fence(content: &str, language: &str) -> String {
    let mut longest = 0;
    let mut current = 0;
    for c in content.chars() {
        if c == '\x60' {
            current += 1;
            longest = longest.max(current);
        } else {
            current = 0;
        }
    }
    let ticks = "\x60".repeat((longest + 1).max(3));
    let newline = if content.ends_with('\n') { "" } else { "\n" };
    format!("{}{}\n{}{}{}\n", ticks, language, content, newline, ticks)
}
