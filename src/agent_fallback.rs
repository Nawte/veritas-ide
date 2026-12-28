//! Text fallbacks for local models that do not return native tool calls.
use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::provider::{CompletionResponse, ToolCall, ToolDef};

fn make_call(turn: usize, index: usize, name: &str, arguments: Value) -> ToolCall {
    ToolCall {
        id: if index == 0 {
            format!("call-{}", turn)
        } else {
            format!("call-{}-{}", turn, index + 1)
        },
        name: name.to_string(),
        arguments,
    }
}

fn parse_object(value: &Value, tools: &[ToolDef]) -> Option<(String, Value)> {
    let obj = value.as_object()?;
    if let Some(inner) = obj.get("tool_call") {
        if let Some(name) = inner.get("name").and_then(Value::as_str) {
            return Some((
                name.to_string(),
                inner.get("arguments").cloned().unwrap_or_else(|| json!({})),
            ));
        }
        if let Some(function) = inner.get("function") {
            return parse_object(&json!({"name": function.get("name"), "arguments": function.get("arguments")}), tools);
        }
        return None;
    }

    let (name, args) = if let Some(function) = obj.get("function").filter(|f| f.is_object()) {
        (
            function.get("name").and_then(Value::as_str)?,
            function.get("arguments").cloned(),
        )
    } else if let Some(name) = obj.get("name").or_else(|| obj.get("tool")).and_then(Value::as_str) {
        (
            name,
            obj.get("arguments").or_else(|| obj.get("parameters")).cloned(),
        )
    } else {
        return None;
    };
    if !tools.iter().any(|t| t.name == name) {
        return None;
    }
    let args = args?;
    if args.is_null() {
        return None;
    }
    Some((name.to_string(), args))
}

fn collect_json(value: &Value, tools: &[ToolDef], turn: usize, out: &mut Vec<ToolCall>) -> bool {
    if let Some((name, args)) = parse_object(value, tools) {
        let index = out.len();
        out.push(make_call(turn, index, &name, args));
        return true;
    }
    let list = value
        .get("tool_calls")
        .and_then(Value::as_array)
        .or_else(|| value.as_array());
    if let Some(list) = list {
        if list.is_empty() {
            return false;
        }
        let mut parsed = Vec::new();
        for item in list {
            match parse_object(item, tools) {
                Some(p) => parsed.push(p),
                None => return false,
            }
        }
        for (name, args) in parsed {
            let index = out.len();
            out.push(make_call(turn, index, &name, args));
        }
        return true;
    }
    false
}

fn looks_like_path(s: &str) -> bool {
    if s.is_empty() || s.len() > 240 || s.contains("://") {
        return false;
    }
    if !s
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '/' | '\\' | '.' | '_' | '-' | ':'))
    {
        return false;
    }
    let base = s.rsplit(['/', '\\']).next().unwrap_or(s);
    match base.rsplit_once('.') {
        Some((stem, ext)) => {
            !stem.is_empty()
                && !ext.is_empty()
                && ext.len() <= 10
                && ext.chars().all(|c| c.is_ascii_alphanumeric())
        }
        None => false,
    }
}

fn clean_label(s: &str) -> String {
    s.trim()
        .trim_matches(|c: char| matches!(c, '\u{60}' | '*' | '#' | '"' | '\'' | ':' | '[' | ']' | '(' | ')'))
        .trim()
        .to_string()
}

fn label_path(line: &str) -> Option<String> {
    let mut t = line.trim();
    t = t.trim_start_matches('#').trim();
    t = t.trim_start_matches("//").trim();
    let lower = t.to_ascii_lowercase();
    for prefix in ["file:", "filename:", "path:", "file =", "write to ", "save to ", "create "] {
        if lower.starts_with(prefix) {
            t = t[prefix.len()..].trim();
            break;
        }
    }
    let candidate = clean_label(t);
    if looks_like_path(&candidate) {
        Some(candidate.replace('\\', "/"))
    } else {
        None
    }
}

fn info_path(info: &str) -> Option<String> {
    for (i, part) in info.split_whitespace().enumerate() {
        for prefix in ["file=", "path=", "filename=", "title="] {
            if let Some(rest) = part.strip_prefix(prefix) {
                let p = clean_label(rest);
                if looks_like_path(&p) {
                    return Some(p.replace('\\', "/"));
                }
            }
        }
        if let Some((_, rest)) = part.split_once(':') {
            let p = clean_label(rest);
            if i == 0 && looks_like_path(&p) {
                return Some(p.replace('\\', "/"));
            }
        }
        let p = clean_label(part);
        if looks_like_path(&p) {
            return Some(p.replace('\\', "/"));
        }
    }
    None
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn requests_write(prompt: &str) -> bool {
    let w = words(prompt);
    let write = [
        "write", "create", "generate", "save", "fix", "update", "replace", "edit", "modify",
        "implement", "add", "rewrite", "regenerate", "change", "apply", "build",
    ];
    let first = w.first().map(String::as_str).unwrap_or("");
    if matches!(first, "explain" | "show" | "what" | "how" | "why" | "describe" | "review" | "read" | "list" | "summarize") {
        return false;
    }
    w.iter().any(|x| write.contains(&x.as_str()))
}

fn prompt_paths(prompt: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for token in prompt.split_whitespace() {
        let t = token
            .trim_matches(|c: char| matches!(c, '\u{60}' | '"' | '\'' | ',' | ';' | '(' | ')' | '@' | '[' | ']'))
            .trim_end_matches(['.', ':', '?', '!']);
        if looks_like_path(t) {
            let p = t.replace('\\', "/");
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// Accepts structured tool calls and text fallbacks for local models.
pub fn response_calls(
    response: &CompletionResponse,
    turn: usize,
    tools: &[ToolDef],
    prompt: &str,
    already_wrote: bool,
) -> Result<Vec<ToolCall>> {
    if !response.tool_calls.is_empty() {
        return Ok(response.tool_calls.clone());
    }
    let text = response.content.trim();
    let mut out = Vec::new();

    if let Ok(value) = serde_json::from_str::<Value>(text) {
        if collect_json(&value, tools, turn, &mut out) {
            return Ok(out);
        }
    }

    // Tagged tool calls emitted as text by some chat templates.
    for (open, close) in [
        ("<tool_call>", "</tool_call>"),
        ("<|tool_call>", "<tool_call|>"),
    ] {
        if text.contains(open) {
            let mut rest = text;
            while let Some(start) = rest.find(open) {
                let after = &rest[start + open.len()..];
                let Some(end) = after.find(close) else {
                    bail!("The model returned an incomplete tool call; no changes from this response were written.");
                };
                let body = after[..end].trim();
                let parsed = serde_json::from_str::<Value>(body).ok();
                if !parsed
                    .as_ref()
                    .map(|v| collect_json(v, tools, turn, &mut out))
                    .unwrap_or(false)
                {
                    bail!("The model returned a tool call that could not be parsed; no changes from this response were written.");
                }
                rest = &after[end + close.len()..];
            }
            if !out.is_empty() {
                return Ok(out);
            }
        }
    }

    let write_intent = requests_write(prompt);
    let blocks = match crate::output_guard::fence_blocks(text) {
        Ok(b) => b,
        Err(e) => {
            if write_intent && !already_wrote {
                return Err(e);
            }
            return Ok(Vec::new());
        }
    };

    // JSON tool calls inside code fences, possibly surrounded by a short explanation.
    let mut json_calls = Vec::new();
    let mut all_json = !blocks.is_empty();
    for block in &blocks {
        let lang = block.info.trim().to_ascii_lowercase();
        if !(lang.is_empty() || lang == "json" || lang == "tool_call") {
            all_json = false;
            break;
        }
        match serde_json::from_str::<Value>(block.content.trim()) {
            Ok(v) if collect_json(&v, tools, turn, &mut json_calls) => {}
            _ => {
                all_json = false;
                break;
            }
        }
    }
    if all_json && !json_calls.is_empty() {
        return Ok(json_calls);
    }

    // A JSON tool call preceded by a short sentence, without a fence.
    if blocks.is_empty() {
        if let Some(start) = text.find("{\"tool_call\"") {
            if let Ok(v) = serde_json::from_str::<Value>(text[start..].trim()) {
                if collect_json(&v, tools, turn, &mut out) {
                    return Ok(out);
                }
            }
        }
        // Multiple newline-separated JSON tool calls.
        let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        if lines.len() > 1 && lines.iter().all(|l| l.starts_with('{')) {
            let mut parsed = Vec::new();
            let ok = lines.iter().all(|l| {
                serde_json::from_str::<Value>(l)
                    .map(|v| collect_json(&v, tools, turn, &mut parsed))
                    .unwrap_or(false)
            });
            if ok && !parsed.is_empty() {
                return Ok(parsed);
            }
        }
    }

    // File contents returned as Markdown code blocks.
    if !write_intent || already_wrote || blocks.is_empty() {
        return Ok(Vec::new());
    }
    let requested = prompt_paths(prompt);
    for block in &blocks {
        let preceding = text[..block.start]
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("");
        let mut path = info_path(&block.info).or_else(|| label_path(preceding));

        // A leading comment can name the file: // src/lib.rs
        if path.is_none() {
            if let Some(first) = block.content.lines().next() {
                let f = first.trim();
                if f.starts_with("//") || f.starts_with("# ") {
                    path = label_path(f);
                }
            }
        }
        if path.is_none() && blocks.len() == 1 && requested.len() == 1 {
            let lang = block.info.trim().to_ascii_lowercase();
            if !matches!(lang.as_str(), "sh" | "bash" | "shell" | "console" | "powershell" | "ps1" | "cmd" | "diff" | "patch")
                || requested[0].ends_with(".sh")
                || requested[0].ends_with(".ps1")
            {
                path = Some(requested[0].clone());
            }
        }
        if let Some(path) = path {
            let index = out.len();
            out.push(make_call(
                turn,
                index,
                "write_file",
                json!({"path": path, "content": block.content}),
            ));
        }
    }
    Ok(out)
}

/// Remove a completed leading reasoning block and trailing control tokens.
pub fn clean_response(content: &str) -> String {
    let mut text = crate::output_guard::strip_trailing_special_tokens(content, None);
    loop {
        let t = text.trim_start();
        if let Some(rest) = t.strip_prefix("<think>") {
            match rest.find("</think>") {
                Some(end) => {
                    text = rest[end + "</think>".len()..].trim_start().to_string();
                    continue;
                }
                None => return String::new(),
            }
        }
        break;
    }
    text
}
