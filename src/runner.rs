//! Terminal command runner (/run), auto-fix loop (/fix), git helpers, named checkpoints, and diff review.
use anyhow::{anyhow, bail, ensure, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::storage::{atomic_write, data_path};
use crate::workspace::Workspace;

// --- Terminal Command Runner ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRecord {
    pub command: String,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub ran_at: String,
}

fn last_run_path(root: &Path) -> Result<PathBuf> {
    data_path(root, "last_run.json")
}

pub fn load_last_run(root: &Path) -> Result<Option<RunRecord>> {
    let path = last_run_path(root)?;
    if !path.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path)?;
    Ok(Some(serde_json::from_str(&text)?))
}

pub fn run_workspace_command(root: &Path, command: &str) -> Result<RunRecord> {
    ensure!(!command.trim().is_empty(), "Command cannot be empty");
    let canonical = root.canonicalize()?;
    let output = if cfg!(windows) {
        Command::new("cmd")
            .args(["/C", command])
            .current_dir(&canonical)
            .output()?
    } else {
        Command::new("sh")
            .args(["-c", command])
            .current_dir(&canonical)
            .output()?
    };

    let record = RunRecord {
        command: command.to_string(),
        exit_code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        ran_at: Utc::now().to_rfc3339(),
    };

    let path = last_run_path(&canonical)?;
    let json = serde_json::to_string_pretty(&record)? + "\n";
    atomic_write(&path, json.as_bytes(), false)?;
    Ok(record)
}

pub fn format_run_record(rec: &RunRecord) -> String {
    let mut parts = vec![format!("$ {} (exit {})", rec.command, rec.exit_code)];
    if !rec.stdout.trim().is_empty() {
        parts.push(rec.stdout.trim_end().to_string());
    }
    if !rec.stderr.trim().is_empty() {
        parts.push(format!("[stderr]\n{}", rec.stderr.trim_end()));
    }
    parts.join("\n")
}

/// Builds a focused auto-fix prompt from the last failed /run command.
pub fn build_fix_prompt(root: &Path, extra_note: Option<&str>) -> Result<String> {
    let last = load_last_run(root)?
        .ok_or_else(|| anyhow!("No previous command recorded. Run '/run <command>' first."))?;
    let mut prompt = format!(
        "The workspace command '{}' exited with code {}.\nAnalyze the exact error output below and propose a minimal, verified fix.\n\nStdout:\n{}\n\nStderr:\n{}",
        last.command,
        last.exit_code,
        last.stdout.chars().take(2500).collect::<String>(),
        last.stderr.chars().take(2500).collect::<String>()
    );
    if let Some(note) = extra_note.filter(|s| !s.trim().is_empty()) {
        prompt.push_str(&format!("\n\nAdditional user guidance: {}", note.trim()));
    }
    Ok(prompt)
}

// --- Git Helpers (Read-only inspection + AI commit-msg drafting; NEVER auto-commits) ---

fn run_git(root: &Path, args: &[&str]) -> Result<String> {
    let canonical = root.canonicalize()?;
    let output = Command::new("git")
        .args(args)
        .current_dir(&canonical)
        .output()
        .map_err(|e| anyhow!("Failed to invoke git: {}", e))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("git {} failed: {}", args.join(" "), stderr.trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

pub fn git_status(root: &Path) -> Result<String> {
    let out = run_git(root, &["status", "--short", "--branch"])?;
    if out.trim().is_empty() {
        Ok("Working tree clean.".to_string())
    } else {
        Ok(out)
    }
}

pub fn git_diff(root: &Path, staged: bool) -> Result<String> {
    let args: &[&str] = if staged { &["diff", "--cached"] } else { &["diff"] };
    let out = run_git(root, args)?;
    if out.trim().is_empty() {
        Ok(if staged { "No staged changes.".to_string() } else { "No unstaged changes.".to_string() })
    } else {
        Ok(out)
    }
}

pub fn git_log(root: &Path, limit: usize) -> Result<String> {
    let n = format!("-n{}", limit.clamp(1, 50));
    run_git(root, &["log", &n, "--oneline", "--decorate"])
}

pub fn git_commit_msg_prompt(root: &Path) -> Result<String> {
    let staged = run_git(root, &["diff", "--cached"])?;
    ensure!(
        !staged.trim().is_empty(),
        "No staged changes found. Stage files with 'git add' before drafting a commit message."
    );
    let truncated: String = staged.chars().take(6000).collect();
    Ok(format!(
        "Draft a concise, conventional Git commit message (subject line <= 72 chars, optional short bullet body) for the following staged diff. Return only the commit message text.\n\n{}",
        truncated
    ))
}

// --- Named Workspace Checkpoints ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointManifest {
    pub name: String,
    pub created_at: String,
    pub files: Vec<String>,
}

fn validate_checkpoint_name(name: &str) -> Result<String> {
    let clean = name.trim();
    ensure!(!clean.is_empty(), "Checkpoint name cannot be empty");
    ensure!(
        clean.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
        "Checkpoint name '{}' may only contain letters, digits, '-' and '_'",
        clean
    );
    Ok(clean.to_string())
}

fn checkpoints_dir(root: &Path) -> Result<PathBuf> {
    data_path(root, "checkpoints")
}

pub fn checkpoint_save(root: &Path, name: &str) -> Result<CheckpointManifest> {
    let clean = validate_checkpoint_name(name)?;
    let ws = Workspace::new(root)?;
    let cp_dir = checkpoints_dir(root)?.join(&clean);
    let files_dir = cp_dir.join("files");
    if cp_dir.exists() {
        fs::remove_dir_all(&cp_dir)?;
    }
    fs::create_dir_all(&files_dir)?;

    let mut saved_files = Vec::new();
    for rel in ws.list_files()? {
        if rel.starts_with(".veritas") {
            continue;
        }
        let src = root.join(&rel);
        let dst = files_dir.join(&rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&src, &dst)?;
        saved_files.push(rel.to_string_lossy().replace('\\', "/"));
    }

    let manifest = CheckpointManifest {
        name: clean,
        created_at: Utc::now().to_rfc3339(),
        files: saved_files,
    };
    let manifest_text = serde_json::to_string_pretty(&manifest)? + "\n";
    atomic_write(&cp_dir.join("manifest.json"), manifest_text.as_bytes(), false)?;
    Ok(manifest)
}

pub fn checkpoint_list(root: &Path) -> Result<Vec<CheckpointManifest>> {
    let dir = checkpoints_dir(root)?;
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut list = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let manifest_path = entry.path().join("manifest.json");
        if manifest_path.is_file() {
            if let Ok(text) = fs::read_to_string(&manifest_path) {
                if let Ok(m) = serde_json::from_str::<CheckpointManifest>(&text) {
                    list.push(m);
                }
            }
        }
    }
    list.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    Ok(list)
}

pub fn checkpoint_restore(root: &Path, name: &str) -> Result<usize> {
    let clean = validate_checkpoint_name(name)?;
    let cp_dir = checkpoints_dir(root)?.join(&clean);
    let manifest_path = cp_dir.join("manifest.json");
    ensure!(manifest_path.is_file(), "Checkpoint '{}' not found", clean);
    let manifest: CheckpointManifest = serde_json::from_str(&fs::read_to_string(&manifest_path)?)?;
    let files_dir = cp_dir.join("files");
    let ws = Workspace::new(root)?;

    let mut restored = 0usize;
    for rel in &manifest.files {
        let src = files_dir.join(rel);
        if src.is_file() {
            let content = fs::read_to_string(&src)?;
            ws.write_atomic_with_backup(rel, &content)?;
            restored += 1;
        }
    }
    Ok(restored)
}

// --- Multi-File Diff Preview & Interactive Approve/Reject ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffDecision {
    Approve,
    Reject,
    ApproveAll,
}

/// Shows a unified diff and prompts for [y] approve, [n] reject, or [a] approve-all.
pub fn review_diff_io<R: BufRead, W: Write>(
    path: &str,
    diff: &str,
    reader: &mut R,
    writer: &mut W,
) -> Result<DiffDecision> {
    writeln!(writer, "\n--- Proposed edit: {} ---\n{}", path, diff)?;
    loop {
        write!(writer, "Apply edit to {}? [y]es / [n]o / [a]ll: ", path)?;
        writer.flush()?;
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(DiffDecision::Reject);
        }
        match line.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => return Ok(DiffDecision::Approve),
            "n" | "no" | "" => return Ok(DiffDecision::Reject),
            "a" | "all" => return Ok(DiffDecision::ApproveAll),
            _ => writeln!(writer, "Please answer y, n, or a.")?,
        }
    }
}
