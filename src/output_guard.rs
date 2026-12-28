//! Validation of model-generated file content before anything is written.
use anyhow::{bail, Result};
use std::path::Path;

use crate::provider::CompletionResponse;

pub fn check_finish(response: &CompletionResponse) -> Result<()> {
    if response.is_truncated() {
        bail!(
            "The model hit its token limit and returned truncated output; no changes were written. \
             Try editing a smaller file or splitting the change into smaller parts."
        );
    }
    Ok(())
}

fn extension(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn is_document(ext: &str) -> bool {
    matches!(ext, "md" | "markdown" | "mdx" | "rst")
}

fn is_brace_language(ext: &str) -> bool {
    matches!(
        ext,
        "rs" | "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" | "c" | "h"
            | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "go" | "java" | "cs" | "kt" | "kts"
            | "swift" | "scala" | "css" | "scss" | "json"
    )
}

/// Return the length of a model control token starting at the beginning of s.
fn special_len(s: &str) -> Option<usize> {
    if !s.starts_with('<') {
        return None;
    }
    let end = s.char_indices().take(64).find(|(_, c)| *c == '>').map(|(i, _)| i)?;
    let inner = &s[1..end];
    let unused = inner
        .strip_prefix("unused")
        .map(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or(false);
    let piped = inner.len() > 2
        && inner.starts_with('|')
        && inner.ends_with('|')
        && inner[1..inner.len() - 1]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    let known = matches!(
        inner,
        "end_of_turn" | "start_of_turn" | "eos" | "bos"
            | "|turn" | "turn|" | "|channel" | "channel|" | "|tool_call" | "tool_call|"
            | "|tool_response" | "tool_response|"
    );
    if unused || piped || known {
        Some(end + 1)
    } else {
        None
    }
}

fn special_tokens(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for (i, c) in text.char_indices() {
        if c == '<' {
            if let Some(len) = special_len(&text[i..]) {
                out.push((i, i + len));
            }
        }
    }
    out
}

/// Remove control tokens that appear only at the very end of generated text.
pub fn strip_trailing_special_tokens(text: &str, before: Option<&str>) -> String {
    let mut current = text.to_string();
    loop {
        let trimmed = current.trim_end();
        let tokens = special_tokens(trimmed);
        match tokens.last() {
            Some(&(start, end))
                if end == trimmed.len()
                    && !before.map(|b| b.contains(&trimmed[start..end])).unwrap_or(false) =>
            {
                let mut next = trimmed[..start].to_string();
                if !next.is_empty() && !next.ends_with('\n') && current[start..].contains('\n') {
                    next.push('\n');
                }
                current = next;
            }
            _ => break,
        }
    }
    current
}

#[derive(Debug, Clone)]
pub struct FenceBlock {
    pub info: String,
    pub content: String,
    pub start: usize,
    pub end: usize,
}

fn fence_marker(line: &str) -> Option<(char, usize, String)> {
    let t = line.trim_start_matches(' ');
    if line.len() - t.len() > 3 {
        return None;
    }
    let c = t.chars().next()?;
    if c != '\u{60}' && c != '~' {
        return None;
    }
    let n = t.chars().take_while(|x| *x == c).count();
    if n < 3 {
        return None;
    }
    Some((c, n, t[n..].trim().to_string()))
}

/// Parse fenced blocks. Returns an error if a block is not closed.
pub fn fence_blocks(text: &str) -> Result<Vec<FenceBlock>> {
    let mut blocks = Vec::new();
    let mut open: Option<(char, usize, String, usize, usize)> = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\n', '\r']);
        if let Some((c, n, info, start, body_start)) = open.as_ref() {
            if let Some((cc, nn, rest)) = fence_marker(bare) {
                if cc == *c && nn >= *n && rest.is_empty() {
                    blocks.push(FenceBlock {
                        info: info.clone(),
                        content: text[*body_start..offset].to_string(),
                        start: *start,
                        end: offset + line.len(),
                    });
                    open = None;
                }
            }
        } else if let Some((c, n, info)) = fence_marker(bare) {
            if !(c == '\u{60}' && info.contains('\u{60}')) {
                open = Some((c, n, info, offset, offset + line.len()));
            }
        }
        offset += line.len();
    }
    if open.is_some() {
        bail!("The model returned an unclosed Markdown code fence; the output appears truncated and no changes were written.");
    }
    Ok(blocks)
}

fn skip_quoted(chars: &[char], mut i: usize, quote: char, escapes: bool) -> Option<usize> {
    i += 1;
    while i < chars.len() {
        if escapes && chars[i] == '\\' {
            i += 2;
            continue;
        }
        if chars[i] == quote {
            if !escapes && quote == '"' && i + 1 < chars.len() && chars[i + 1] == '"' {
                i += 2;
                continue;
            }
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

struct Structure {
    open: usize,
    extra_close: usize,
    unterminated: bool,
}

fn scan_structure(text: &str, ext: &str) -> Structure {
    let c: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut depth = 0usize;
    let mut extra = 0usize;
    let mut unterminated = false;
    let rust = ext == "rs";

    while i < c.len() {
        let ch = c[i];
        let next = c.get(i + 1).copied();

        if ch == '/' && next == Some('/') && ext != "css" {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '/' && next == Some('*') {
            i += 2;
            let mut nesting = 1;
            while i < c.len() && nesting > 0 {
                if rust && c[i] == '/' && c.get(i + 1) == Some(&'*') {
                    nesting += 1;
                    i += 2;
                } else if c[i] == '*' && c.get(i + 1) == Some(&'/') {
                    nesting -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if nesting > 0 {
                unterminated = true;
            }
            continue;
        }

        // Rust raw strings: r"...", r#"..."#, br#"..."#.
        let boundary = i == 0 || !(c[i - 1].is_alphanumeric() || c[i - 1] == '_');
        if rust && boundary && (ch == 'r' || ((ch == 'b' || ch == 'c') && next == Some('r'))) {
            let mut j = if ch == 'r' { i + 1 } else { i + 2 };
            let hash_start = j;
            while c.get(j) == Some(&'#') {
                j += 1;
            }
            let hashes = j - hash_start;
            if c.get(j) == Some(&'"') {
                j += 1;
                let mut closed = false;
                while j < c.len() {
                    if c[j] == '"' && (0..hashes).all(|k| c.get(j + 1 + k) == Some(&'#')) {
                        j += 1 + hashes;
                        closed = true;
                        break;
                    }
                    j += 1;
                }
                if !closed {
                    unterminated = true;
                }
                i = j;
                continue;
            }
        }

        // C++ raw strings: R"delim(...)delim".
        if matches!(ext, "cc" | "cpp" | "cxx" | "hpp" | "hh" | "h")
            && ch == 'R'
            && next == Some('"')
        {
            let mut j = i + 2;
            while j < c.len() && j < i + 19 && c[j] != '(' {
                j += 1;
            }
            if c.get(j) == Some(&'(') {
                let delim: String = c[i + 2..j].iter().collect();
                let close: Vec<char> = format!("){}\"", delim).chars().collect();
                j += 1;
                let mut found = None;
                while j + close.len() <= c.len() {
                    if c[j..j + close.len()] == close[..] {
                        found = Some(j + close.len());
                        break;
                    }
                    j += 1;
                }
                match found {
                    Some(end) => i = end,
                    None => {
                        unterminated = true;
                        i = c.len();
                    }
                }
                continue;
            }
        }

        if ch == '"' {
            let verbatim = ext == "cs"
                && i > 0
                && (c[i - 1] == '@' || (i > 1 && c[i - 1] == '$' && c[i - 2] == '@'));
            match skip_quoted(&c, i, '"', !verbatim) {
                Some(end) => i = end,
                None => {
                    unterminated = true;
                    break;
                }
            }
            continue;
        }

        if ch == '\u{60}'
            && matches!(ext, "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" | "go")
        {
            match skip_quoted(&c, i, ch, ext != "go") {
                Some(end) => i = end,
                None => {
                    unterminated = true;
                    break;
                }
            }
            continue;
        }

        if ch == '\'' {
            if rust {
                // Distinguish character literals from lifetimes and labels.
                if next == Some('\\') {
                    let mut j = i + 3;
                    while j < c.len() && j <= i + 12 && c[j] != '\'' {
                        j += 1;
                    }
                    if c.get(j) == Some(&'\'') {
                        i = j + 1;
                        continue;
                    }
                } else if next.is_some() && c.get(i + 2) == Some(&'\'') {
                    i += 3;
                    continue;
                }
                i += 1;
                continue;
            }
            // C++ digit separators such as 1'000.
            if i > 0
                && c[i - 1].is_ascii_digit()
                && next.map(|n| n.is_ascii_digit()).unwrap_or(false)
            {
                i += 1;
                continue;
            }
            // JSX text can contain apostrophes. Only treat a quote as a literal
            // when it closes on the same line.
            let mut j = i + 1;
            let mut closed = None;
            while j < c.len() && c[j] != '\n' {
                if c[j] == '\\' {
                    j += 2;
                    continue;
                }
                if c[j] == '\'' {
                    closed = Some(j + 1);
                    break;
                }
                j += 1;
            }
            i = closed.unwrap_or(i + 1);
            continue;
        }

        if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            if depth == 0 {
                extra += 1;
            } else {
                depth -= 1;
            }
        }
        i += 1;
    }
    Structure { open: depth, extra_close: extra, unterminated }
}

/// Validate and normalize a complete file generated by a model.
/// unwrap_fence is true when the model was asked to return a whole file as text.
pub fn prepare_file(
    path: &str,
    before: Option<&str>,
    generated: &str,
    unwrap_fence: bool,
) -> Result<String> {
    let ext = extension(path);
    let mut content = strip_trailing_special_tokens(generated, before);

    if unwrap_fence {
        if is_document(&ext) {
            // A document may legitimately contain code fences. Only unwrap an
            // outer fence explicitly marked as Markdown.
            let trimmed = content.trim();
            if let Some((_, _, info)) = trimmed.lines().next().and_then(fence_marker) {
                if matches!(info.to_ascii_lowercase().as_str(), "md" | "markdown") {
                    let blocks = fence_blocks(trimmed)?;
                    if blocks.len() == 1 && blocks[0].start == 0 && blocks[0].end == trimmed.len() {
                        content = blocks[0].content.clone();
                    }
                }
            }
            if let Err(e) = fence_blocks(&content) {
                let previously_unclosed = before.map(|b| fence_blocks(b).is_err()).unwrap_or(false);
                if !previously_unclosed {
                    return Err(e);
                }
            }
        } else {
            let trimmed = content.trim();
            let first = trimmed.lines().next().unwrap_or("");
            if fence_marker(first).is_some() {
                let blocks = fence_blocks(trimmed)?;
                if blocks.len() == 1 && blocks[0].start == 0 && blocks[0].end == trimmed.len() {
                    content = blocks[0].content.clone();
                } else {
                    bail!("The model returned multiple or ambiguous Markdown code blocks instead of one complete file; no changes were written.");
                }
            } else {
                // Accept a short introduction followed by exactly one fenced file.
                let has_fence = trimmed
                    .lines()
                    .any(|l| fence_marker(l).map(|(_, _, info)| !info.is_empty()).unwrap_or(false));
                let original_has_fence = before
                    .map(|b| b.contains("\u{60}\u{60}\u{60}") || b.contains("~~~"))
                    .unwrap_or(false);
                if has_fence && !original_has_fence {
                    let blocks = fence_blocks(trimmed)?;
                    if blocks.len() == 1
                        && trimmed[blocks[0].end..].trim().is_empty()
                        && trimmed[..blocks[0].start].trim().lines().count() <= 2
                    {
                        content = blocks[0].content.clone();
                    }
                }
            }
        }
    } else if !is_document(&ext) {
        // Agent tool arguments normally contain raw file content. Still reject
        // an unclosed wrapper and unwrap a complete wrapper around source code.
        let trimmed = content.trim();
        if let Some((c, _, info)) = trimmed.lines().next().and_then(fence_marker) {
            let code = is_brace_language(&ext)
                || matches!(ext.as_str(), "py" | "pyw" | "rb" | "sh" | "ps1" | "sql" | "toml" | "yaml" | "yml");
            if code && c == '\u{60}' && !info.contains('\u{60}') {
                let blocks = fence_blocks(trimmed)?;
                if blocks.len() == 1 && blocks[0].end == trimmed.len() {
                    content = blocks[0].content.clone();
                }
            }
        }
    }

    content = strip_trailing_special_tokens(&content, before);

    if content.trim().is_empty() {
        bail!("The model returned an empty file; no changes were written.");
    }

    for (start, end) in special_tokens(&content) {
        let token = &content[start..end];
        if !before.map(|b| b.contains(token)).unwrap_or(false) {
            bail!(
                "The model returned a leaked control token ({}) inside the generated file; no changes were written.",
                token
            );
        }
    }

    if is_brace_language(&ext) {
        let s = scan_structure(&content, &ext);
        if s.open > 0 || s.extra_close > 0 {
            bail!(
                "The model returned unbalanced braces for {} ({} unclosed, {} unexpected closing); the output appears truncated and no changes were written.",
                path,
                s.open,
                s.extra_close
            );
        }
        if s.unterminated {
            bail!(
                "The model returned an unterminated string or comment for {}; the output appears truncated and no changes were written.",
                path
            );
        }
    }
    Ok(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fenced(lang: &str, body: &str) -> String {
        let f = "\u{60}".repeat(3);
        format!("{}{}\n{}{}\n", f, lang, body, f)
    }

    #[test]
    fn extracts_complete_fences_and_rejects_unclosed_fences() {
        let good = fenced("rust", "fn main() {}\n");
        assert_eq!(prepare_file("a.rs", Some(""), &good, true).unwrap(), "fn main() {}\n");
        let bad = format!("{}rust\nfn main() {{}}\n", "\u{60}".repeat(3));
        assert!(prepare_file("a.rs", Some("old"), &bad, true).unwrap_err().to_string().contains("unclosed Markdown"));
        assert!(prepare_file("a.rs", Some("old"), &bad, false).is_err());
    }

    #[test]
    fn strips_trailing_control_tokens_and_rejects_internal_ones() {
        assert_eq!(
            prepare_file("a.rs", None, "fn main() {}\n<unused56>", true).unwrap(),
            "fn main() {}\n"
        );
        assert_eq!(
            prepare_file("a.rs", None, "fn main() {}<|im_end|><|endoftext|>", false).unwrap().trim(),
            "fn main() {}"
        );
        let wrapped = fenced("rust", "fn main() {}\n<unused56>\n");
        assert_eq!(prepare_file("a.rs", None, &wrapped, true).unwrap(), "fn main() {}\n");
        assert!(prepare_file("a.rs", None, "fn main() { <unused56> }\n", true).is_err());
        assert!(prepare_file("a.rs", None, "fn main() {\n<unused56>", true).is_err());
        assert!(prepare_file("a.rs", None, "<unused56>", true).is_err());
    }

    #[test]
    fn rejects_unbalanced_braces_in_brace_languages() {
        for path in ["a.rs", "a.js", "a.ts", "a.c", "a.go", "a.java"] {
            assert!(prepare_file(path, Some("original"), "void f() {\n", true).is_err(), "{}", path);
            assert!(prepare_file(path, Some("original"), "void f() {}\n}", true).is_err(), "{}", path);
        }
        assert!(prepare_file("a.py", None, "print('{')\n", true).is_ok());
    }

    #[test]
    fn ignores_braces_in_strings_comments_chars_and_lifetimes() {
        let rust = r####"
// }
/* { /* } */ { */
fn f<'a>(x: &'a str) -> &'a str {
    let _a = '{';
    let _b = '\'';
    let _c = "}}";
    let _d = r#"} {"#;
    x
}
"####;
        assert!(prepare_file("a.rs", None, rust, true).is_ok());
        let tick = '\u{60}';
        let js = "const a = ".to_string() + &tick.to_string() + "} text" + &tick.to_string() + ";\n// {\nfunction f() { return '}'; }\n";
        assert!(prepare_file("a.js", None, &js, true).is_ok());
    }

    #[test]
    fn rejects_empty_output_and_preserves_markdown() {
        assert!(prepare_file("a.rs", Some("fn main() {}"), "", true).is_err());
        assert!(prepare_file("a.rs", Some("fn main() {}"), " \n\t", true).is_err());
        let doc = format!("# Title\n\n{}", fenced("rust", "fn main() {}\n"));
        assert_eq!(prepare_file("README.md", Some("# Old"), &doc, true).unwrap(), doc);
        let broken = format!("# Title\n\n{}rust\nfn main() {{}}\n", "\u{60}".repeat(3));
        assert!(prepare_file("README.md", Some("# Old"), &broken, true).is_err());
    }

    #[test]
    fn keeps_control_tokens_already_present_in_original() {
        let original = "const TOKEN: &str = \"<|im_end|>\";\n";
        assert_eq!(prepare_file("a.rs", Some(original), original, true).unwrap(), original);
    }
}
