use anyhow::{anyhow, Result};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

pub struct Workspace {
    root: PathBuf,
    ignore_dirs: Vec<String>,
}

impl Workspace {
    /// Creates a new workspace manager, canonicalizing the root path.
    pub fn new(root: impl AsRef<Path>) -> anyhow::Result<Self> {
        let root = root.as_ref().canonicalize()?;
        Ok(Workspace {
            root,
            ignore_dirs: vec![".git".to_string(), "target".to_string(), "node_modules".to_string(), ".idea".to_string(), ".vscode".to_string()],
        })
    }

    /// Prevents path traversal by ensuring the resolved path remains within the workspace root.
    pub fn resolve_safe_path(&self, rel: impl AsRef<Path>) -> anyhow::Result<PathBuf> {
        let p = PathBuf::from(rel.as_ref());

        // Check for absolute paths or explicit traversal components (..)
        if p.is_absolute() || p.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
            return Err(anyhow!("Path traversal detected: Cannot resolve '{}' outside workspace root.", rel.as_ref().display()));
        }

        let full_path = self.root.join(&p);

        // Check if the path resolves outside the root directory (e.g., using '..')
        if !full_path.starts_with(&self.root) {
            return Err(anyhow!("Path traversal detected: Cannot resolve '{}' outside workspace root.", rel.as_ref().display()));
        }

        Ok(full_path)
    }

    /// Checks whether a workspace-relative path is ignored by default rules or `.veritasignore`.
    pub fn is_ignored(&self, rel: &Path, is_dir: bool) -> bool {
        let matcher = crate::rules::IgnoreMatcher::load(&self.root);
        matcher.is_ignored(rel, is_dir)
    }

    /// Recursively walks the directory, respecting ignore directories and `.veritasignore`, and returns sorted relative paths.
    pub fn list_files(&self) -> anyhow::Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        let ignored: HashSet<&str> = self.ignore_dirs.iter().map(|s| s.as_str()).collect();
        let matcher = crate::rules::IgnoreMatcher::load(&self.root);

        fn walk(
            current: &Path,
            workspace: &Workspace,
            relative_path: PathBuf,
            results: &mut Vec<PathBuf>,
            ignored: &HashSet<&str>,
            matcher: &crate::rules::IgnoreMatcher,
        ) -> anyhow::Result<()> {
            if current == Path::new("..") || current.file_name().is_none() {
                return Ok(());
            }

            let metadata = fs::metadata(current)?;
            if metadata.is_dir() {
                // Check if this directory should be ignored
                let dir_name = current.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if !relative_path.as_os_str().is_empty()
                    && (ignored.contains(dir_name) || matcher.is_ignored(&relative_path, true))
                {
                    return Ok(());
                }

                for entry in fs::read_dir(current)? {
                    let entry = entry?;
                    let path = entry.path();
                    // Calculate the relative path for the next level
                    let new_relative_path = relative_path.join(entry.file_name());
                    walk(&path, workspace, new_relative_path, results, ignored, matcher)?;
                }
            } else if metadata.is_file() {
                let relative = current.strip_prefix(&workspace.root).unwrap().to_path_buf();
                if !matcher.is_ignored(&relative, false) {
                    results.push(relative);
                }
            }
            Ok(())
        }

        walk(&self.root, self, PathBuf::new(), &mut files, &ignored, &matcher)?;

        // Sort and deduplicate paths for consistent output
        files.sort();
        files.dedup();

        Ok(files)
    }

    /// Reads content from a file path with line numbers, optionally restricting the range.
    pub fn read_numbered(&self, rel: impl AsRef<Path>, start_line: Option<usize>, end_line: Option<usize>) -> anyhow::Result<String> {
        let safe_path = self.resolve_safe_path(rel)?;
        let content = fs::read_to_string(&safe_path)?;
        let lines: Vec<&str> = content.lines().collect();

        if lines.is_empty() { return Ok(String::new()); }

        // Convert 1-based user input to 0-based indices
        let start = start_line.map(|l| l.saturating_sub(1)).unwrap_or(0);
        let end = end_line.map(|l| (l - 1).min(lines.len().saturating_sub(1))).unwrap_or(lines.len().saturating_sub(1));

        if start >= lines.len() || start > end {
            return Ok("".to_string());
        }

        let mut output = String::new();
        for (i, line) in lines.iter().enumerate() {
            // Check if the current index i is within the desired 0-based range [start, end]
            if i >= start && i <= end {
                output.push_str(&format!("   {} | {}\n", i + 1, line));
            }
        }

        Ok(output)
    }

    /// Generates a unified diff preview string.
    pub fn unified_diff(old: &str, new: &str, path_label: &str) -> String {
        // Calculate the number of lines in the new content for the hunk header
        let added_lines = new.lines().count();

        format!(
            "--- a/{}\n+++ b/{}\n@@ -1,{} +1,{} @@\n-{}\n+{}"
        , path_label, path_label, old.lines().count(), added_lines, old.trim(), new.trim())
    }

    /// Writes content atomically, backing up the existing file to <file>.bak.
    pub fn write_atomic_with_backup(&self, rel: impl AsRef<Path>, content: &str) -> anyhow::Result<PathBuf> {
        let safe_path = self.resolve_safe_path(rel)?;

        // Ensure parent directories exist before proceeding with write/backup operations
        if let Some(parent) = safe_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let backup_path = safe_path.with_extension("bak");

        // Save a versioned snapshot before changing anything.
        let snapshot = crate::undo::snapshot(&self.root, &safe_path, content)?;
        let result = self.write_with_legacy_backup(&safe_path, &backup_path, content);
        if result.is_err() {
            if let Some(id) = snapshot {
                let _ = crate::undo::discard(&self.root, &id);
            }
        }
        result
    }

    fn write_with_legacy_backup(&self, safe_path: &Path, backup_path: &Path, content: &str) -> anyhow::Result<PathBuf> {
        // 1. Backup existing file
        if fs::metadata(&safe_path).is_ok() {
            fs::copy(safe_path, backup_path)?;
        } else {
            // If the file doesn't exist, ensure no old backup exists for clean state
            let _ = fs::remove_file(backup_path);
        }

        // 2. Write to a temporary file in the same directory
        let temp_dir = safe_path.parent().unwrap_or(self.root.as_ref());
        let temp_path = temp_dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));

        fs::write(&temp_path, content)?;
        if let Ok(meta) = fs::metadata(safe_path) {
            let _ = fs::set_permissions(&temp_path, meta.permissions());
        }

        // 3. Atomically replace the target file
        if let Err(error) = fs::rename(&temp_path, safe_path) {
            let _ = fs::remove_file(&temp_path);
            return Err(error.into());
        }

        Ok(safe_path.to_path_buf())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;
    use std::env;
    use std::fs;
    use std::path::PathBuf;
    use uuid::Uuid;

    // Helper function to set up a workspace in a temporary directory.
    fn setup_workspace(initial_files: &[(&str, &str)]) -> anyhow::Result<(Workspace, PathBuf)> {
        let temp_dir = env::temp_dir().join(format!("veritas_test_{}", Uuid::new_v4()));
        fs::create_dir_all(&temp_dir)?;

        // Use the actual path for canonicalization in Workspace::new
        let ws = Workspace::new(temp_dir.as_path())?;

        for (rel_path, content) in initial_files {
            let full_path = temp_dir.join(PathBuf::from(rel_path));
            if let Some(parent) = full_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&full_path, content)?;
        }

        Ok((ws, temp_dir))
    }


    #[test]
    fn test_new_and_root() -> anyhow::Result<()> {
        let temp_dir = env::temp_dir().join(format!("veritas_test_{}", Uuid::new_v4()));
        fs::create_dir_all(&temp_dir)?;

        // We must use the actual path for canonicalization in Workspace::new
        let ws = Workspace::new(temp_dir.as_path())?;
        
        // Compare canonicalized paths using .to_owned() as suggested by compiler fix
        assert_eq!(ws.root, temp_dir.canonicalize()?.into_os_string().to_owned());

        fs::remove_dir_all(&temp_dir)?;
        Ok(())
    }

    #[test]
    fn test_resolve_safe_path_success() -> anyhow::Result<()> {
        let temp_dir = env::temp_dir().join(format!("veritas_test_{}", Uuid::new_v4()));
        fs::create_dir_all(&temp_dir)?;

        let ws = Workspace::new(temp_dir.as_path())?;
        let safe_path = ws.resolve_safe_path("data/file.txt")?;

        assert!(safe_path.starts_with(&ws.root));
        assert!(safe_path.ends_with("data/file.txt"));

        fs::remove_dir_all(&temp_dir)?;
        Ok(())
    }

    #[test]
    fn test_resolve_safe_path_traversal_failure() -> anyhow::Result<()> {
        let temp_dir = env::temp_dir().join(format!("veritas_test_{}", Uuid::new_v4()));
        fs::create_dir_all(&temp_dir)?;

        let ws = Workspace::new(temp_dir.as_path())?;

        // Attempting to go outside the root
        let result = ws.resolve_safe_path("../outside_file.txt");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Path traversal detected"));

        fs::remove_dir_all(&temp_dir)?;
        Ok(())
    }

    #[test]
    fn test_list_files_basic() -> anyhow::Result<()> {
        let temp_dir = env::temp_dir().join(format!("veritas_test_{}", Uuid::new_v4()));
        fs::create_dir_all(&temp_dir)?;

        // Setup files and directories
        fs::create_dir_all(temp_dir.join("data"))?;
        fs::create_dir_all(temp_dir.join("src/components"))?;
        fs::write(temp_dir.join("README.md"), "readme")?;
        fs::write(temp_dir.join("src/main.rs"), "main")?;
        fs::write(temp_dir.join("data/config.toml"), "cfg")?;

        let ws = Workspace::new(temp_dir.as_path())?;
        let files = ws.list_files()?;
        
        // Expected paths are relative to the workspace root (temp_dir)
        assert_eq!(files.len(), 3);
        let expected: Vec<PathBuf> = vec![
            PathBuf::from("README.md"),
            PathBuf::from("data/config.toml"),
            PathBuf::from("src/main.rs"),
        ];
        for file in &expected {
            assert!(files.contains(file));
        }

        fs::remove_dir_all(&temp_dir)?;
        Ok(())
    }

    #[test]
    fn test_list_files_ignore_dirs() -> anyhow::Result<()> {
        let temp_dir = env::temp_dir().join(format!("veritas_test_{}", Uuid::new_v4()));
        fs::create_dir_all(&temp_dir)?;

        // Setup files and directories
        fs::create_dir_all(temp_dir.join("src"))?;
        // Create ignored directories and files inside them
        fs::create_dir_all(temp_dir.join("node_modules/lib"))?;
        fs::write(temp_dir.join("node_modules/package.json"), "{}")?;
        fs::create_dir_all(temp_dir.join(".git/hooks"))?;
        fs::write(temp_dir.join(".git/HEAD"), "head")?;

        // Create visible files
        fs::write(temp_dir.join("src/visible.rs"), "ok")?;

        let ws = Workspace::new(temp_dir.as_path())?;
        let files = ws.list_files()?;
        assert_eq!(files.len(), 1);
        assert_eq!(files[0], PathBuf::from("src/visible.rs"));

        fs::remove_dir_all(&temp_dir)?;
        Ok(())
    }

    #[test]
    fn test_read_numbered_full() -> anyhow::Result<()> {
        let temp_dir = env::temp_dir().join(format!("veritas_test_{}", Uuid::new_v4()));
        fs::create_dir_all(&temp_dir)?;

        let ws = Workspace::new(temp_dir.as_path())?;
        let file_path = "test_file.txt";
        let full_path = temp_dir.join(file_path);
        fs::write(&full_path, "Line 1\nLine 2\nLine 3\nLine 4")?;

        // Read all lines (None, None)
        let content = ws.read_numbered(file_path, None, None)?;
        assert!(content.contains("   1 | Line 1"));
        assert!(content.contains("   4 | Line 4"));
        assert_eq!(content.lines().count(), 4);

        // Test reading only the first line (Start=1, End=1)
        let content_single = ws.read_numbered(file_path, Some(1), Some(1))?;
        assert!(content_single.contains("   1 | Line 1"));
        assert!(!content_single.contains("   2 | Line 2"));

        // Test reading only the last line (Start=4, End=4)
        let content_last = ws.read_numbered(file_path, Some(4), Some(4))?;
        assert!(content_last.contains("   4 | Line 4"));
        assert!(!content_last.contains("   3 | Line 3"));

        fs::remove_dir_all(&temp_dir)?;
        Ok(())
    }

    #[test]
    fn test_read_numbered_range() -> anyhow::Result<()> {
        let temp_dir = env::temp_dir().join(format!("veritas_test_{}", Uuid::new_v4()));
        fs::create_dir_all(&temp_dir)?;

        let ws = Workspace::new(temp_dir.as_path())?;
        let file_path = "test_file.txt";
        let full_path = temp_dir.join(file_path);
        fs::write(&full_path, "Line 1\nLine 2\nLine 3\nLine 4")?;

        // Read lines 2 through 3 (inclusive) -> Indices 1 to 2
        let content = ws.read_numbered(file_path, Some(2), Some(3))?;
        assert!(content.contains("   2 | Line 2"));
        assert!(content.contains("   3 | Line 3"));
        assert!(!content.contains("   1 | Line 1"));

        // Read lines 1 through 4 (all)
        let content_full = ws.read_numbered(file_path, Some(1), Some(4))?;
        assert!(content_full.contains("   1 | Line 1"));
        assert!(content_full.contains("   4 | Line 4"));

        fs::remove_dir_all(&temp_dir)?;
        Ok(())
    }

    #[test]
    fn test_unified_diff() {
        let old = "Old line one\nOld line two";
        let new = "New line one\nNew line three";
        let path = "src/component.rs";
        // Old: 2 lines (1-2). New: 2 lines (1,3). Hunk header should be @@ -1,2 +1,2 @@
        let diff = Workspace::unified_diff(old, new, path);

        assert!(diff.contains("--- a/src/component.rs"));
        assert!(diff.contains("+++ b/src/component.rs"));
        // The hunk header should reflect the change: 2 lines removed (1-2), 2 lines added (1,3) -> Wait, new has 2 lines.
        assert!(diff.contains("@@ -1,2 +1,2 @@")); 
        assert!(diff.contains("-Old line one"));
        assert!(diff.contains("+New line one"));
    }

    #[test]
    fn test_write_atomic_with_backup() -> anyhow::Result<()> {
        let temp_dir = env::temp_dir().join(format!("veritas_test_{}", Uuid::new_v4()));
        fs::create_dir_all(&temp_dir)?;

        // Setup files and directories
        fs::create_dir_all(temp_dir.join("data"))?;
        let ws = Workspace::new(temp_dir.as_path())?;
        let file_path = "data/original.txt";
        let full_path = temp_dir.join(file_path);

        // Setup initial content
        fs::write(&full_path, "Initial content")?;

        // 1. Overwrite existing file -> backup holds "Initial content"
        let new_content = "Updated and safe content.";
        let written_path = ws.write_atomic_with_backup(file_path, new_content)?;
        assert!(written_path.exists());
        assert_eq!(fs::read_to_string(&written_path)?, new_content);

        // The backup path must be relative to the workspace root, not CWD.
        let backup_path = written_path.with_extension("bak");
        assert!(backup_path.exists());
        assert_eq!(fs::read_to_string(&backup_path)?, "Initial content");

        // 2. Second write -> backup holds "Updated and safe content."
        let final_content = "Final version.";
        let written_path_2 = ws.write_atomic_with_backup(file_path, final_content)?;
        assert!(written_path_2.exists());
        assert_eq!(fs::read_to_string(&written_path_2)?, final_content);
        // The backup should now reflect the content from step 1's write
        assert_eq!(fs::read_to_string(&backup_path)?, new_content);

        fs::remove_dir_all(&temp_dir)?;
        Ok(())
    }
}

