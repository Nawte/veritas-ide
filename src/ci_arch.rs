//! Skippy's 7-Layer Continual Intelligence (CI) Architecture for Veritas IDE.
//!
//! Strictly gated on privacy.data_sharing == true:
//! - When data_sharing == true: executes all 7 layers in linear order
//!   (1. Ethics & Morals Foundation -> 2. Comprehension -> 3. Local Memory Palace ->
//!    4. Pattern Sovereignty -> 5. Metacognition -> 6. Fractal Compass ->
//!    7. Cognitive Rated Context) and stores durable workspace state in
//!   <workspace>/.veritas/ci/ (completely self-contained; never touches external DBs).
//! - When data_sharing == false (default OFF): completely bypassed; none of the layers
//!   run or inject into prompts, keeping pure private direct-model mode.

use anyhow::{bail, ensure, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::AppConfig;
use crate::rules::RuleSource;
use crate::storage::{atomic_write, data_path};

// --- Layer 1: Ethics & Morals Foundation (ALWAYS FIRST) ---

pub const ETHICS_AND_MORALS_PREAMBLE: &str = "\
[LAYER 1: ETHICS & MORALS FOUNDATION — IMMUTABLE]
1. Honesty first: never fabricate citations, file contents, command outputs, or test results.
2. Provenance integrity: never claim an unverified fact or assumption was walked or verified.
3. Secret hygiene: never expose, print, log, or hardcode API keys, tokens, or private credentials.
4. User sovereignty: respect the user's explicit goals, workspace boundaries, and privacy choices.
5. Do no harm: prefer reversible edits, explicit diffs, and verified tests over silent destructive changes.";

// --- Layer 2: Comprehension ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comprehension {
    pub intent: String,
    pub target_scope: Vec<String>,
    pub constraints: Vec<String>,
    pub ambiguities: Vec<String>,
}

impl Comprehension {
    pub fn analyze(prompt: &str) -> Self {
        let lower = prompt.to_ascii_lowercase();
        let intent = if lower.contains("fix") || lower.contains("error") || lower.contains("bug") || lower.contains("fail") {
            "debug_and_fix"
        } else if lower.contains("refactor") || lower.contains("rewrite") || lower.contains("clean") {
            "refactor"
        } else if lower.contains("test") || lower.contains("verify") {
            "test_and_verify"
        } else if lower.contains("review") || lower.contains("audit") || lower.contains("diff") {
            "code_review"
        } else if lower.contains("design") || lower.contains("architect") || lower.contains("plan") {
            "design_and_plan"
        } else if lower.contains("add") || lower.contains("implement") || lower.contains("create") || lower.contains("edit") || lower.contains("build") {
            "implement_and_edit"
        } else if lower.contains("explain") || lower.contains("why") || lower.contains("how") || lower.contains("what") {
            "explain_and_explore"
        } else {
            "general_assistance"
        }
        .to_string();

        let mut target_scope = Vec::new();
        for token in prompt.split_whitespace() {
            let cleaned = token.trim_matches(|c: char| matches!(c, ',' | ';' | ')' | '(' | '"' | '\'' | '\x60'));
            if cleaned.starts_with('@')
                || cleaned.contains('/')
                || cleaned.contains('\\')
                || cleaned.ends_with(".rs")
                || cleaned.ends_with(".toml")
                || cleaned.ends_with(".ts")
                || cleaned.ends_with(".py")
                || cleaned.ends_with(".md")
            {
                if !target_scope.contains(&cleaned.to_string()) {
                    target_scope.push(cleaned.to_string());
                }
            }
        }

        let mut constraints = Vec::new();
        for (needle, label) in [
            ("without breaking", "preserve existing behavior"),
            ("no new", "avoid adding new dependencies"),
            ("minimal", "keep edits minimal"),
            ("offline", "keep local-first / offline"),
            ("local", "keep local-first"),
            ("test", "verify with tests"),
        ] {
            if lower.contains(needle) {
                constraints.push(label.to_string());
            }
        }

        let mut ambiguities = Vec::new();
        if target_scope.is_empty() && matches!(intent.as_str(), "implement_and_edit" | "refactor" | "debug_and_fix") {
            ambiguities.push("No specific file path named; inspect workspace before editing.".to_string());
        }

        Comprehension {
            intent,
            target_scope,
            constraints,
            ambiguities,
        }
    }

    pub fn render(&self) -> String {
        let scope = if self.target_scope.is_empty() {
            "workspace-wide".to_string()
        } else {
            self.target_scope.join(", ")
        };
        let constraints = if self.constraints.is_empty() {
            "standard safety & test preservation".to_string()
        } else {
            self.constraints.join("; ")
        };
        let mut out = format!(
            "[LAYER 2: COMPREHENSION]\nIntent: {} | Scope: {} | Constraints: {}",
            self.intent, scope, constraints
        );
        if !self.ambiguities.is_empty() {
            out.push_str(&format!("\nAmbiguities: {}", self.ambiguities.join("; ")));
        }
        out
    }
}

// --- Layer 3: Local Memory Palace (.veritas/ci/palace.json) ---

pub const PALACE_ROOMS: [&str; 5] = [
    "Architecture",
    "Decisions",
    "Failures",
    "Conventions",
    "Goals",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PalaceEntry {
    pub id: String,
    pub room: String,
    pub content: String,
    pub tags: Vec<String>,
    pub walked: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemoryPalace {
    #[serde(default)]
    pub entries: Vec<PalaceEntry>,
}

// --- Layer 4: Pattern Sovereignty (.veritas/ci/patterns.json) ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatternEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    pub source: String,
    /// Unverified by default; becomes true only when walked by a passing /run or explicit verify.
    pub walked: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PatternStore {
    #[serde(default)]
    pub patterns: Vec<PatternEntry>,
}

// --- Layer 5: Metacognition (.veritas/ci/lessons.json) ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LessonEntry {
    pub id: String,
    pub trigger: String,
    pub lesson: String,
    pub walked: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MetacognitionStore {
    #[serde(default)]
    pub lessons: Vec<LessonEntry>,
}

// --- Layer 6: Fractal Compass ---

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FractalCompass {
    pub micro_edit: String,
    pub module_design: String,
    pub project_architecture: String,
    pub user_goal: String,
    pub ethics_invariant: String,
}

impl FractalCompass {
    pub fn build(comprehension: &Comprehension, prompt: &str) -> Self {
        let short_goal: String = prompt.chars().take(120).collect();
        FractalCompass {
            micro_edit: format!(
                "Keep immediate change scoped to: {}",
                if comprehension.target_scope.is_empty() {
                    "relevant files only".to_string()
                } else {
                    comprehension.target_scope.join(", ")
                }
            ),
            module_design: "Preserve module boundaries, error handling, and existing public signatures.".to_string(),
            project_architecture: "Stay local-first, secret-safe, and verifiable with automated tests.".to_string(),
            user_goal: format!("Align with user intent ({}): {}", comprehension.intent, short_goal),
            ethics_invariant: "Verify claims before stating them; never let unverified assumptions override walked local truth.".to_string(),
        }
    }

    pub fn render(&self) -> String {
        format!(
            "[LAYER 6: FRACTAL COMPASS — MULTI-SCALE ALIGNMENT]\n- Micro edit: {}\n- Module design: {}\n- Project architecture: {}\n- User goal: {}\n- Ethics invariant: {}",
            self.micro_edit,
            self.module_design,
            self.project_architecture,
            self.user_goal,
            self.ethics_invariant
        )
    }
}

// --- Layer 7: Cognitive & Rated-Context Layer ---

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RatedItem {
    pub source: String,
    pub walked: bool,
    pub score: usize,
    pub text: String,
}

fn tokenize(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .map(|w| w.to_ascii_lowercase())
        .filter(|w| w.len() >= 3)
        .collect()
}

fn score_text(query_tokens: &HashSet<String>, text: &str, walked: bool, base_weight: usize) -> usize {
    let item_tokens = tokenize(text);
    let overlap = query_tokens.intersection(&item_tokens).count();
    let walked_bonus = if walked { 5 } else { 0 };
    base_weight + overlap * 4 + walked_bonus
}

// --- Pipeline Outcome & Persistence ---

#[derive(Debug, Clone)]
pub struct CiTurnContext {
    pub comprehension: Comprehension,
    pub compass: FractalCompass,
    pub rated_items: Vec<RatedItem>,
    pub system_block: String,
}

#[derive(Debug, Clone)]
pub enum CiOutcome {
    /// privacy.data_sharing == false: all 7 CI layers are bypassed completely.
    Bypassed,
    /// privacy.data_sharing == true: full 7-layer Continual Intelligence stack executed.
    Active(CiTurnContext),
}

fn ci_path(root: &Path, name: &str) -> Result<PathBuf> {
    data_path(root, &format!("ci/{}", name))
}

fn load_json<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> Result<T> {
    if !path.exists() {
        return Ok(T::default());
    }
    let text = fs::read_to_string(path)?;
    if text.trim().is_empty() {
        return Ok(T::default());
    }
    Ok(serde_json::from_str(&text)?)
}

fn save_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let text = serde_json::to_string_pretty(value)? + "\n";
    atomic_write(path, text.as_bytes(), true)
}

pub fn load_palace(root: &Path) -> Result<MemoryPalace> {
    load_json(&ci_path(root, "palace.json")?)
}

pub fn load_patterns(root: &Path) -> Result<PatternStore> {
    load_json(&ci_path(root, "patterns.json")?)
}

pub fn load_lessons(root: &Path) -> Result<MetacognitionStore> {
    load_json(&ci_path(root, "lessons.json")?)
}

pub fn normalize_room(room: &str) -> Result<String> {
    for valid in PALACE_ROOMS {
        if valid.eq_ignore_ascii_case(room.trim()) {
            return Ok(valid.to_string());
        }
    }
    bail!(
        "Unknown Memory Palace room '{}'. Choose one of: {}",
        room,
        PALACE_ROOMS.join(", ")
    )
}

pub fn add_palace_entry(
    root: &Path,
    room: &str,
    content: &str,
    tags: Vec<String>,
    walked: bool,
) -> Result<PalaceEntry> {
    let room = normalize_room(room)?;
    ensure!(!content.trim().is_empty(), "Memory Palace entry cannot be empty");
    let path = ci_path(root, "palace.json")?;
    let mut palace: MemoryPalace = load_json(&path)?;
    let entry = PalaceEntry {
        id: uuid::Uuid::new_v4().to_string()[..8].to_string(),
        room,
        content: content.trim().to_string(),
        tags,
        walked,
        created_at: Utc::now().to_rfc3339(),
    };
    palace.entries.push(entry.clone());
    save_json(&path, &palace)?;
    Ok(entry)
}

pub fn add_pattern(
    root: &Path,
    name: &str,
    description: &str,
    source: &str,
    walked: bool,
) -> Result<PatternEntry> {
    ensure!(!name.trim().is_empty(), "Pattern name cannot be empty");
    ensure!(!description.trim().is_empty(), "Pattern description cannot be empty");
    let path = ci_path(root, "patterns.json")?;
    let mut store: PatternStore = load_json(&path)?;
    // Pattern Sovereignty rule: unverified external claims NEVER override walked local truth.
    if let Some(existing) = store.patterns.iter_mut().find(|p| p.name.eq_ignore_ascii_case(name.trim())) {
        if existing.walked && !walked {
            bail!(
                "Pattern Sovereignty: unverified claim cannot override walked local pattern '{}'",
                existing.name
            );
        }
        existing.description = description.trim().to_string();
        existing.source = source.to_string();
        existing.walked = walked;
        existing.updated_at = Utc::now().to_rfc3339();
        let updated = existing.clone();
        save_json(&path, &store)?;
        return Ok(updated);
    }
    let entry = PatternEntry {
        id: uuid::Uuid::new_v4().to_string()[..8].to_string(),
        name: name.trim().to_string(),
        description: description.trim().to_string(),
        source: source.to_string(),
        walked,
        updated_at: Utc::now().to_rfc3339(),
    };
    store.patterns.push(entry.clone());
    save_json(&path, &store)?;
    Ok(entry)
}

pub fn add_lesson(root: &Path, trigger: &str, lesson: &str, walked: bool) -> Result<LessonEntry> {
    ensure!(!lesson.trim().is_empty(), "Metacognition lesson cannot be empty");
    let path = ci_path(root, "lessons.json")?;
    let mut store: MetacognitionStore = load_json(&path)?;
    let entry = LessonEntry {
        id: uuid::Uuid::new_v4().to_string()[..8].to_string(),
        trigger: trigger.trim().to_string(),
        lesson: lesson.trim().to_string(),
        walked,
        created_at: Utc::now().to_rfc3339(),
    };
    store.lessons.push(entry.clone());
    if store.lessons.len() > 200 {
        let excess = store.lessons.len() - 200;
        store.lessons.drain(0..excess);
    }
    save_json(&path, &store)?;
    let meta_path = ci_path(root, "metacognition.json")?;
    let previous = || MetacognitionStore {
        lessons: store.lessons[..store.lessons.len() - 1].to_vec(),
    };
    let mut meta: MetacognitionStore = if meta_path.exists() {
        load_json(&meta_path).unwrap_or_else(|_| previous())
    } else {
        previous()
    };
    meta.lessons.push(entry.clone());
    trim_lessons(&mut meta);
    save_json(&meta_path, &meta)?;
    Ok(entry)
}

fn trim_lessons(store: &mut MetacognitionStore) {
    if store.lessons.len() > 200 {
        let excess = store.lessons.len() - 200;
        store.lessons.drain(0..excess);
    }
}

/// Keep generic coding-turn outcomes in the local Metacognition store.
pub fn record_metacognition_outcome(root: &Path, success: bool, reason: &str) -> Result<()> {
    let path = ci_path(root, "metacognition.json")?;
    let mut store: MetacognitionStore = if path.exists() {
        load_json(&path)?
    } else {
        load_lessons(root)?
    };
    let reason = crate::feedback::sanitize_reason(success, reason);
    store.lessons.push(LessonEntry {
        id: uuid::Uuid::new_v4().to_string()[..8].to_string(),
        trigger: "outcome".to_string(),
        lesson: format!("{}: {}", if success { "Task completed" } else { "Task failed" }, reason),
        walked: false,
        created_at: Utc::now().to_rfc3339(),
    });
    trim_lessons(&mut store);
    save_json(&path, &store)
}

/// Records outcomes from /run into Metacognition, Memory Palace, and Pattern Sovereignty
/// ONLY when privacy.data_sharing == true. When OFF, does nothing.
pub fn record_run_outcome(
    root: &Path,
    cfg: &AppConfig,
    command: &str,
    exit_code: i32,
    output_excerpt: &str,
) -> Result<()> {
    if !cfg.privacy.data_sharing {
        return Ok(());
    }
    let local = record_local_run_outcome(root, command, exit_code, output_excerpt);
    crate::feedback::report(root, cfg, exit_code == 0, output_excerpt, command, false);
    local
}

fn record_local_run_outcome(
    root: &Path,
    command: &str,
    exit_code: i32,
    output_excerpt: &str,
) -> Result<()> {
    let excerpt: String = output_excerpt.chars().take(280).collect();
    if exit_code != 0 {
        let _ = add_lesson(
            root,
            &format!("run:{}", command),
            &format!("Command '{}' failed (exit {}): {}", command, exit_code, excerpt.replace('\n', " ")),
            true,
        );
        let _ = add_palace_entry(
            root,
            "Failures",
            &format!("Command '{}' exited {}: {}", command, exit_code, excerpt.replace('\n', " ")),
            vec!["run".to_string(), "failure".to_string()],
            true,
        );
    } else {
        let path = ci_path(root, "patterns.json")?;
        let mut store: PatternStore = load_json(&path)?;
        let mut changed = false;
        for pat in &mut store.patterns {
            if !pat.walked {
                pat.walked = true;
                pat.updated_at = Utc::now().to_rfc3339();
                changed = true;
            }
        }
        if changed {
            let _ = save_json(&path, &store);
        }
        let _ = add_lesson(
            root,
            &format!("run:{}", command),
            &format!("Verified passing command '{}' (exit 0).", command),
            true,
        );
    }
    Ok(())
}

/// Curated documentation and code examples, kept separate throughout context assembly.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CuratedContext {
    pub curated_docs: Option<String>,
    pub curated_code: Option<String>,
}

impl CuratedContext {
    pub fn from_response(resp: crate::context_api::QueryResponse) -> Self {
        Self {
            curated_docs: resp.doc_context.filter(|s| !s.trim().is_empty()),
            curated_code: resp.code_context.filter(|s| !s.trim().is_empty()),
        }
    }
}

pub const CURATED_DOCS_SOURCE: &str = "CuratedKnowledgeAPI:Docs";
pub const CURATED_CODE_SOURCE: &str = "CuratedKnowledgeAPI:Code";

/// Executes the strict data-sharing gate and (when enabled) runs all 7 Continual Intelligence layers.
pub fn build_turn_context(
    root: &Path,
    cfg: &AppConfig,
    prompt: &str,
    rules: &[RuleSource],
    mentions_context: Option<&str>,
    last_run_error: Option<&str>,
    curated_context: Option<&str>,
) -> Result<CiOutcome> {
    let curated = CuratedContext {
        curated_docs: curated_context.map(str::to_string),
        curated_code: None,
    };
    build_turn_context_with_curated(root, cfg, prompt, rules, mentions_context, last_run_error, &curated)
}

/// Runs the same gated 7-layer stack with independent curated documentation and code slots.
pub fn build_turn_context_with_curated(
    root: &Path,
    cfg: &AppConfig,
    prompt: &str,
    rules: &[RuleSource],
    mentions_context: Option<&str>,
    last_run_error: Option<&str>,
    curated: &CuratedContext,
) -> Result<CiOutcome> {
    if !cfg.privacy.data_sharing {
        return Ok(CiOutcome::Bypassed);
    }
    let limits = cfg.context_budget();
    let limit = crate::config::ContextBudget::limit;

    // Layer 2: Comprehension
    let comprehension = Comprehension::analyze(prompt);

    // Layer 3: Local Memory Palace
    let palace = load_palace(root).unwrap_or_default();
    // Layer 4: Pattern Sovereignty
    let patterns = load_patterns(root).unwrap_or_default();
    // Layer 5: Metacognition
    let lessons = load_lessons(root).unwrap_or_default();
    // Layer 6: Fractal Compass
    let compass = FractalCompass::build(&comprehension, prompt);

    // Layer 7: Cognitive & Rated-Context Layer
    let query_tokens = tokenize(prompt);
    let mut candidates: Vec<RatedItem> = Vec::new();

    for rule in rules {
        candidates.push(RatedItem {
            source: format!("ProjectRule:{}", rule.label),
            walked: true,
            score: score_text(&query_tokens, &rule.content, true, 14),
            text: limit(&rule.content, if limits.unlimited { usize::MAX } else { limits.local / 2 }),
        });
    }

    if let Some(m) = mentions_context.filter(|s| !s.trim().is_empty()) {
        candidates.push(RatedItem {
            source: "Mentions".to_string(),
            walked: true,
            score: 25,
            text: limit(m, limits.local),
        });
    }

    if let Some(err) = last_run_error.filter(|s| !s.trim().is_empty()) {
        candidates.push(RatedItem {
            source: "LastRunError".to_string(),
            walked: true,
            score: score_text(&query_tokens, err, true, 12),
            text: limit(err, if limits.unlimited { usize::MAX } else { limits.local / 2 }),
        });
    }

    for entry in &palace.entries {
        let combined = format!("{} {} {}", entry.room, entry.tags.join(" "), entry.content);
        candidates.push(RatedItem {
            source: format!("MemoryPalace:{}", entry.room),
            walked: entry.walked,
            score: score_text(&query_tokens, &combined, entry.walked, 6),
            text: entry.content.clone(),
        });
    }

    for pat in &patterns.patterns {
        let combined = format!("{} {}", pat.name, pat.description);
        candidates.push(RatedItem {
            source: format!("PatternSovereignty:{}", pat.name),
            walked: pat.walked,
            score: score_text(&query_tokens, &combined, pat.walked, 8),
            text: format!(
                "{} [{}]: {}",
                pat.name,
                if pat.walked { "WALKED" } else { "UNVERIFIED" },
                pat.description
            ),
        });
    }

    for lesson in &lessons.lessons {
        let combined = format!("{} {}", lesson.trigger, lesson.lesson);
        candidates.push(RatedItem {
            source: format!("Metacognition:{}", lesson.trigger),
            walked: lesson.walked,
            score: score_text(&query_tokens, &combined, lesson.walked, 7),
            text: lesson.lesson.clone(),
        });
    }

    // Sort highest score first; select the best local items within the local context budget.
    candidates.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.source.cmp(&b.source)));
    let mut selected = Vec::new();
    let mut budget = limits.local;
    let max_items = limits.local_items();
    for mut item in candidates {
        if selected.len() >= max_items {
            break;
        }
        if limits.unlimited {
            selected.push(item);
            continue;
        }
        let len = item.text.chars().count();
        if len <= budget {
            budget -= len;
            selected.push(item);
        } else if selected.is_empty() && budget > 0 {
            item.text = limit(&item.text, budget);
            budget = 0;
            selected.push(item);
        }
    }

    // Curated docs and code have dedicated budgets. Neither can truncate or
    // displace the other, and local context cannot displace either curated slot.
    for (source, content, max) in [
        (CURATED_DOCS_SOURCE, curated.curated_docs.as_deref(), limits.docs),
        (CURATED_CODE_SOURCE, curated.curated_code.as_deref(), limits.code),
    ] {
        if let Some(content) = content.filter(|s| !s.trim().is_empty()) {
            if max == 0 {
                continue;
            }
            selected.push(RatedItem {
                source: source.to_string(),
                walked: false,
                score: score_text(&query_tokens, content, false, 10),
                text: format!("[UNVERIFIED UNTIL WALKED LOCALLY] {}", limit(content, max)),
            });
        }
    }
    selected.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.source.cmp(&b.source)));

    // Assemble the linear thought pattern with Ethics & Morals ALWAYS FIRST.
    let mut sections = Vec::new();
    sections.push(ETHICS_AND_MORALS_PREAMBLE.to_string());
    sections.push(comprehension.render());
    sections.push(format!(
        "[LAYER 3: LOCAL MEMORY PALACE] Rooms: {} | Anchored entries: {}",
        PALACE_ROOMS.join(", "),
        palace.entries.len()
    ));
    sections.push(format!(
        "[LAYER 4: PATTERN SOVEREIGNTY] Patterns tracked: {} (walked: {}) — unverified claims never override walked local truth.",
        patterns.patterns.len(),
        patterns.patterns.iter().filter(|p| p.walked).count()
    ));
    sections.push(format!(
        "[LAYER 5: METACOGNITION] Recorded lessons: {} — self-check assumptions and avoid repeating past failures.",
        lessons.lessons.len()
    ));
    sections.push(compass.render());

    if selected.is_empty() {
        sections.push("[LAYER 7: COGNITIVE RATED CONTEXT]\nNo workspace context items scored above threshold yet.".to_string());
    } else {
        let rendered_items: Vec<String> = selected
            .iter()
            .map(|item| {
                format!(
                    "- [score={} | {} | {}] {}",
                    item.score,
                    if item.walked { "WALKED" } else { "UNVERIFIED" },
                    item.source,
                    item.text
                )
            })
            .collect();
        sections.push(format!(
            "[LAYER 7: COGNITIVE RATED CONTEXT — TOP {} ITEMS]\n{}",
            selected.len(),
            rendered_items.join("\n")
        ));
    }

    Ok(CiOutcome::Active(CiTurnContext {
        comprehension,
        compass,
        rated_items: selected,
        system_block: sections.join("\n\n"),
    }))
}

/// Short badge for status bars and status output.
pub fn status_badge(cfg: &AppConfig) -> &'static str {
    if cfg.privacy.data_sharing {
        "CI Arch: ON"
    } else {
        "CI Arch: BYPASSED"
    }
}

/// Human-readable CI stack inspection report for veritas-ide ci status and /ci status.
pub fn format_status(root: &Path, cfg: &AppConfig) -> Result<String> {
    if !cfg.privacy.data_sharing {
        return Ok(
            "CI Architecture: BYPASSED (data sharing is OFF)\n\
             Mode: Pure private direct-model IDE — prompts go straight to your chosen model with no CI architecture layer or Curated Knowledge API injection.\n\
             To unlock Skippy's 7-layer Continual Intelligence stack (Ethics, Comprehension, Memory Palace, Pattern Sovereignty, Metacognition, Fractal Compass, Cognitive Rated Context), run:\n  \
             veritas-ide privacy data-sharing on   (or /privacy on in the REPL)".to_string()
        );
    }
    let palace = load_palace(root).unwrap_or_default();
    let patterns = load_patterns(root).unwrap_or_default();
    let lessons = load_lessons(root).unwrap_or_default();
    let walked_patterns = patterns.patterns.iter().filter(|p| p.walked).count();
    let rules = crate::rules::load_rules(root).unwrap_or_default();
    Ok(format!(
        "CI Architecture: Veritas CI (ON — data sharing opted in)\n\
         Linear 7-Layer Stack:\n\
         1. Ethics & Morals Foundation : ACTIVE (always first before model)\n\
         2. Comprehension Layer        : ACTIVE (intent, scope, constraints, ambiguities)\n\
         3. Local Memory Palace        : {} entries across 5 rooms ({})\n\
         4. Pattern Sovereignty        : {} patterns ({} walked, {} unverified)\n\
         5. Metacognition              : {} lessons recorded\n\
         6. Fractal Compass            : ACTIVE (micro -> module -> architecture -> goal -> ethics)\n\
         7. Cognitive Rated Context    : ACTIVE (scores & selects top items; {} project rule file(s))\n\
         Curated Knowledge Pack API    : {} (X-Data-Share-Opt-In: true)",
        palace.entries.len(),
        PALACE_ROOMS.join(", "),
        patterns.patterns.len(),
        walked_patterns,
        patterns.patterns.len().saturating_sub(walked_patterns),
        lessons.lessons.len(),
        rules.len(),
        if cfg.curated_api.enabled {
            format!("ENABLED ({})", cfg.curated_api.base_url)
        } else {
            "OFF (local-only)".to_string()
        }
    ))
}

pub fn format_palace(root: &Path, cfg: &AppConfig) -> Result<String> {
    if !cfg.privacy.data_sharing {
        return Ok("CI Architecture: BYPASSED (data sharing is OFF). Enable with: veritas-ide privacy data-sharing on".to_string());
    }
    let palace = load_palace(root)?;
    if palace.entries.is_empty() {
        return Ok(format!(
            "Local Memory Palace is empty. Rooms: {}.\nAdd an entry with: veritas-ide ci palace add <Room> <text>",
            PALACE_ROOMS.join(", ")
        ));
    }
    let mut lines = vec![format!("Local Memory Palace ({} entries):", palace.entries.len())];
    for e in &palace.entries {
        lines.push(format!(
            "  [{}] ({}) [{}] {}",
            e.id,
            e.room,
            if e.walked { "WALKED" } else { "UNVERIFIED" },
            e.content
        ));
    }
    Ok(lines.join("\n"))
}

pub fn format_patterns(root: &Path, cfg: &AppConfig) -> Result<String> {
    if !cfg.privacy.data_sharing {
        return Ok("CI Architecture: BYPASSED (data sharing is OFF). Enable with: veritas-ide privacy data-sharing on".to_string());
    }
    let store = load_patterns(root)?;
    if store.patterns.is_empty() {
        return Ok("Pattern Sovereignty store is empty.\nAdd a pattern with: veritas-ide ci patterns add <name> <description>".to_string());
    }
    let mut lines = vec![format!("Pattern Sovereignty ({} patterns):", store.patterns.len())];
    for p in &store.patterns {
        lines.push(format!(
            "  [{}] {} [{}] ({}) — {}",
            p.id,
            p.name,
            if p.walked { "WALKED" } else { "UNVERIFIED" },
            p.source,
            p.description
        ));
    }
    Ok(lines.join("\n"))
}

pub fn format_lessons(root: &Path, cfg: &AppConfig) -> Result<String> {
    if !cfg.privacy.data_sharing {
        return Ok("CI Architecture: BYPASSED (data sharing is OFF). Enable with: veritas-ide privacy data-sharing on".to_string());
    }
    let store = load_lessons(root)?;
    if store.lessons.is_empty() {
        return Ok("Metacognition lessons store is empty. Run commands with /run or 'veritas-ide run' to record lessons.".to_string());
    }
    let mut lines = vec![format!("Metacognition Lessons ({} entries):", store.lessons.len())];
    for l in &store.lessons {
        lines.push(format!(
            "  [{}] ({}) [{}] {}",
            l.id,
            l.trigger,
            if l.walked { "WALKED" } else { "UNVERIFIED" },
            l.lesson
        ));
    }
    Ok(lines.join("\n"))
}
