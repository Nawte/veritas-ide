# Continual Intelligence Veritas IDE

**A fast, local-first Rust AI coding IDE — 6.1 MB single binary, zero accounts, zero hidden telemetry.**

Veritas IDE is a free, open-source terminal coding assistant. Use the local model you already run, optionally bring in a frontier model as a senior developer, and compare plain model chat against Skippy's 7-layer Continual Intelligence (CI) architecture on your own hardware.

## What's new in v1.0.4

- **Full curated documentation and code:** `agent` and `edit` give curated documentation and curated code examples separate context slots, so long documentation no longer pushes code examples out of the prompt.
- **Configurable context budget:** choose Standard (48,000 characters), High (96,000), Max (unlimited), or a custom character count in `veritas-ide setup`. Change it later with `veritas-ide config set ci.context_budget_chars <standard|high|max|characters>`, or override it for one process with `VERITAS_CONTEXT_BUDGET_CHARS`. The budget is split into 25% documentation, 50% code, and 25% local context. A workspace without its own budget inherits the global setting. The model's own context window still applies.
- **Curated API key from the environment:** when no curated API key is saved in the configuration, Veritas IDE reads `CURATED_API_KEY` for runtime use without saving it. A saved configuration key takes precedence.

Data Sharing remains opt-in. With Data Sharing OFF, Veritas IDE bypasses the Continual Intelligence stack and the Curated Knowledge Pack API.

## What's new in v1.0.3

- **More reliable local agent:** `veritas-ide agent` accepts native tool calls, text-based tool calls, and labeled code blocks. An empty or truncated response is retried once without native tool calling; if the model still produces no usable output, the command exits with an error.
- **Opt-in context for single-file edits:** with Data Sharing ON, `veritas-ide edit` uses the 7-layer Continual Intelligence stack and the Curated Knowledge Pack API, and sends the same anonymous four-field outcome signal. With Data Sharing OFF (the default), editing stays local.
- **Longer default local model timeout:** 300 seconds (5 minutes) by default.
- **Protection against incomplete writes:** `edit` and `agent` reject truncated or malformed generated files and remove isolated trailing model control tokens.

## What's new in v1.0.2

- **Built-in REA MCP preset:** optionally enable local software and binary analysis with `veritas-ide mcp enable rea` (requires Node.js). See [MCP presets](#mcp-servers-and-the-rea-preset).
- **Configurable local model timeout:** 60 seconds by default. Change it with `veritas-ide config set local.timeout_secs <seconds>`.
- **Free trial:** 7 days with 100 free Curated Knowledge Pack API calls. On the **$10 Starter Pack**, turning **Data Sharing ON** doubles your API credit to **2,000 pulls** (**$10 value** at $5 per 1,000 calls), making the IDE effectively free to build your first local program. Data Sharing is optional and off by default.

## Quick Install (Windows)

1. Download **`veritas-ide-windows-x64.zip`** from [GitHub Releases](https://github.com/Nawte/veritas-ide/releases/latest).
2. Unzip it and double-click **`install.cmd`**, or run this in PowerShell:
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\install.ps1
   ```
3. Follow **`veritas-ide setup`** (the installer starts `veritas-ide setup --global` automatically).
4. Open a new terminal in your project folder and run `veritas-ide repl`.

Optional: Start with a **7-day free trial with 100 free Curated Knowledge Pack API calls** before buying the **$10 one-time Starter Pack**. After the trial, [buy the $10 one-time Starter Pack](https://buy.stripe.com/dRm6oGdfwbuncLW4PcbMQ00) for **$5 of Curated Knowledge Pack API credit** (**1,000 pulls**, or **2,000 pulls** with opt-in Data Sharing ON). Veritas IDE itself remains free and open-source.

The installer is per-user and needs no administrator rights. To verify your download, compare the output of `Get-FileHash .\veritas-ide-windows-x64.zip -Algorithm SHA256` with the published `.sha256` file. See [installer/INSTALL.md](installer/INSTALL.md) for installation and uninstall details (in the downloaded zip, this file is `INSTALL.md`).

### Build from source

Requires a stable Rust toolchain (2021 edition).

```bash
git clone https://github.com/Nawte/veritas-ide.git
cd veritas-ide
cargo build --release
cargo test
```

The binary is written to `target/release/veritas-ide` (`veritas-ide.exe` on Windows).

## Try the Side-by-Side Self-Demo (Data Sharing OFF vs. ON)

Start your local model server and open a terminal in an empty project folder. To let the AI create and edit files, enable writes for that terminal first:

```powershell
$env:VERITAS_ALLOW_WRITE = "1"
```

On macOS/Linux, use `export VERITAS_ALLOW_WRITE=1`.

### 1. Build with Data Sharing OFF

```bash
veritas-ide privacy data-sharing off
veritas-ide repl
```

This is plain private direct-model mode: the CI architecture is bypassed, and with a local model nothing leaves your machine. In the interactive session, ask:

```text
Build a small Python command-line to-do list that stores tasks in a JSON file, with add, list, and done commands.
```

Note how long it takes and how many corrections it needs. Then run your tests or a quick check, for example `/run python todo.py list`, and type `/quit`.

### 2. Turn Data Sharing ON

```bash
veritas-ide privacy data-sharing on
veritas-ide ci status
veritas-ide repl
```

This activates **Skippy's 7-Layer Continual Intelligence Architecture**:

1. **Ethics & Morals Foundation** — always first.
2. **Comprehension** — identifies intent, scope, constraints, and ambiguities.
3. **Local Memory Palace** — remembers architecture, decisions, failures, conventions, and goals.
4. **Pattern Sovereignty** — separates patterns you have walked and verified from unverified claims.
5. **Metacognition** — records lessons from runs, failures, and senior-developer help.
6. **Fractal Compass** — connects small changes to the module, architecture, goal, and ethics.
7. **Cognitive Rated Context** — scores and selects the most relevant context for the model.

You can also connect the optional **Curated Knowledge Pack API** during `veritas-ide setup`.

### 3. Run the next build and compare

On the same hardware and with the same model, ask for a follow-up:

```text
Add due dates and filtering to the to-do list, keep the existing commands working, and add tests.
```

See the difference in speed, continuity, and fewer dead ends yourself — no marketing faith required. For a closer comparison, start two separate project folders and give both the same initial prompt, one with Data Sharing OFF and one with it ON. Inspect what the CI mode learned with `/ci palace`, `/ci patterns`, and `/ci lessons`. Results depend on your model and hardware.

## Strict Privacy Boundary

- **Telemetry is permanently OFF** and cannot be enabled.
- **Data Sharing is OFF by default.**
- **When Data Sharing is OFF (the default)**, Veritas IDE sends **zero feedback and zero other traffic to the Curated Knowledge Pack API**. The CI architecture is bypassed. With a local model and no other external services selected, there is zero network traffic.
- **When you opt ON** and have connected a Curated Knowledge Pack API, Veritas IDE sends a best-effort background HTTP POST to `<curated API URL>/v1/feedback` after a coding turn, chat, edit, or run command. The request times out after 2 seconds. Its JSON body contains **only these four fields**, for example:

  ```json
  {"outcome":"failure","reason":"compile_error","language":"rust","version":"1.0.4"}
  ```

  - `outcome`: `success` or `failure`.
  - `reason`: a short category chosen from a fixed list, such as `completed`, `compile_error`, `test_failure`, `timeout`, or `unspecified_failure`.
  - `language`: a generic programming language, such as `rust`, `python`, `go`, or `unknown`.
  - `version`: the Veritas IDE version.

  The feedback request does not include your API key. If no Curated Knowledge Pack API is connected, no feedback is sent. Lessons and outcomes are also kept locally in `.veritas/ci/metacognition.json` (and `.veritas/ci/lessons.json`) when Data Sharing is ON.
- Veritas IDE's feedback never includes **your code, prompts, project content, file paths, or personal details**.

Other connections happen only for features you choose:

- **Local models** run on the local server you select.
- **Frontier models**, if you switch to or escalate to one, receive the prompt and context needed to answer, under that provider's terms.
- **The optional Curated Knowledge Pack API** is used only when Data Sharing is ON. It receives generic programming keywords selected from a fixed list, plus your chosen specialty and API key, to retrieve relevant knowledge. Your original prompt is not sent.
- **MCP servers** that you configure can communicate as those tools require.

Change your choice at any time:

```bash
veritas-ide privacy status
veritas-ide privacy data-sharing on
veritas-ide privacy data-sharing off
```

Inside the interactive session, use `/privacy on` or `/privacy off`. Add `--global` to the CLI toggle to change your global user configuration.

## Recommended Hybrid Setup

Choose **Option 1 (Hybrid — Recommended)** in `veritas-ide setup`:

- **Primary Programmer — local model ($0 local compute).** Veritas IDE automatically probes **LM Studio, Ollama, Jan, GPT4All, KoboldCpp, oobabooga/Text-Gen-WebUI (and TabbyAPI), vLLM/LocalAI, and llama.cpp**.
- **COO / Senior Developer — optional frontier model.** Choose `openai`, `anthropic`, `xai`, or `gemini`. Use `/senior-dev` (alias `/escalate`) for tough bugs or architecture reviews. It attaches the latest failing `/run` output, and when CI is ON, the lesson is handed back to **Metacognition** for your local programmer.

Local-only and Frontier-only setups are also available.

```bash
veritas-ide discover
veritas-ide models --discover
veritas-ide setup
veritas-ide status
veritas-ide escalate "Review the latest failure and suggest a fix"
```

Frontier API keys can be supplied through `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `XAI_API_KEY`, or `GEMINI_API_KEY`. Set `VERITAS_FRONTIER_MODEL` to choose a specific frontier model. Frontier providers may charge for their own usage.

## Curated Knowledge Pack Access & Optional Support

**Veritas IDE itself is free and open-source.** The optional Curated Knowledge Pack API starts with a **7-day free trial with 100 free API calls** before you buy the **$10 one-time Starter Pack**. After the trial, the optional **$10 one-time Starter Pack** includes **$5 of Curated Knowledge Pack API credit** (**1,000 pulls**, or **2,000 pulls** with opt-in Data Sharing ON). On the **$10 Starter Pack**, turning **Data Sharing ON** doubles your API credit to **2,000 pulls** (**$10 value** at $5 per 1,000 calls), making the IDE effectively free to build your first local program. The Stripe checkout charges $10 immediately upon purchase; there is no automatic charge when the trial ends.

> **[Buy the $10 Starter Pack](https://buy.stripe.com/dRm6oGdfwbuncLW4PcbMQ00)**

If Veritas IDE is useful to you, optional donations to support development are welcome. A donation link will be added here when available. Donations are never required to use the IDE.

## Built with Continual Intelligence

Veritas IDE was itself built over **15 phases** with a local Gemma 4B model as the primary programmer, curated knowledge, and senior-developer help when needed.

| Measure | Original 15-phase build |
|---|---:|
| Curated Knowledge API calls | **227** |
| Retail value of those calls | **$1.135** |
| Local Gemma 4B tokens | **2,228,529** (**$0.00**) |
| Escalation tokens | **12,336** |

The automated test suite for v1.0.1 passed **151/151 tests** (one additional live test is ignored by default). The figures above cover the original 15-phase build, not the later feature additions.

## Features & Command Reference

Use `--workspace <path>` (or `-w <path>`) to target a project other than the current directory. Run `veritas-ide <command> --help` for details.

### Coding workflow

| Feature | How to use it |
|---|---|
| Interactive session | `veritas-ide repl` |
| One-shot question | `veritas-ide chat "Explain this project"` |
| Edit a file | `veritas-ide edit src/main.rs "Add input validation"` (preview by default) |
| Project rules | Create `.veritasrules` and `.veritas/rules/*.md`, or run `veritas-ide rules init`, `rules show`, `rules list` |
| Exclude files | Add patterns to `.veritasignore` |
| Attach context | `@file:src/main.rs`, `@src/main.rs`, `@folder:src`, `@git`, `@errors` |
| Run and fix | `/run cargo test`, then `/fix`; or `veritas-ide run cargo test` |
| Review a change | `/review src/main.rs <new content>` shows a unified diff; approve or reject with `y`, `n`, or `a` |
| Git helpers | `veritas-ide git status`, `git diff [--staged]`, `git log -n 10`, `git commit-msg` (drafts a message; never commits automatically) |
| Checkpoints | `veritas-ide checkpoint save before-refactor`, `checkpoint list`, `checkpoint restore before-refactor` |
| CI architecture | `veritas-ide ci status`, `ci palace`, `ci patterns`, `ci lessons` |
| MCP servers and tools | `veritas-ide mcp list` shows configured servers; `veritas-ide mcp tools` or `/mcp` in the interactive session lists tools |

AI file writes and AI shell commands are disabled by default. Enable them for your current PowerShell terminal with:

```powershell
$env:VERITAS_ALLOW_WRITE = "1"   # allow AI file writes
$env:VERITAS_ALLOW_SHELL = "1"   # allow AI shell commands
$env:VERITAS_ALLOW_MCP = "1"     # allow AI calls to configured MCP tools
```

### MCP servers and the REA preset

Veritas IDE includes an optional built-in preset for [REA (Reverse Engineer Anything)](https://github.com/morluto/rea), an MIT-licensed local software and binary analysis MCP server. It is off until you enable it and requires Node.js with `npx`.

```text
veritas-ide mcp presets
veritas-ide mcp enable rea
veritas-ide mcp enable rea --global
veritas-ide mcp list
veritas-ide mcp tools
veritas-ide mcp disable rea
```

Restart Veritas IDE after changing MCP settings. See [mcp/README.md](mcp/README.md) for manual configuration, requirements, and attribution.

### Sessions, configuration, templates, and backups

```bash
# Sessions
veritas-ide sessions list
veritas-ide sessions new
veritas-ide sessions show <id>
veritas-ide sessions resume <id> "Continue where we left off"
veritas-ide sessions save <id> session.json
veritas-ide sessions export <id> session.md
veritas-ide sessions export <id> session.json --format json
veritas-ide sessions import session.json
veritas-ide sessions search "database"
veritas-ide sessions rename <id> "New title"
veritas-ide sessions delete <id>

# Configuration
veritas-ide config show
veritas-ide config path
veritas-ide config get local.model
veritas-ide config set local.model <model>
veritas-ide config get local.timeout_secs
veritas-ide config set local.timeout_secs <seconds>
veritas-ide config save
veritas-ide config export config-backup.toml
veritas-ide config import config-backup.toml --merge

# Prompt templates (use {{variable}} placeholders)
veritas-ide templates save review "Review {{file}} for bugs"
veritas-ide templates list
veritas-ide templates show review
veritas-ide templates render review --var file=src/main.rs
veritas-ide templates export templates.json
veritas-ide templates import templates.json
veritas-ide templates delete review

# Undo AI file edits
veritas-ide undo list
veritas-ide undo last
veritas-ide undo <backup-id>

# Full backup and restore
veritas-ide export-all veritas-backup.json
veritas-ide import-all veritas-backup.json

# Shell completions
veritas-ide completions powershell --output veritas-ide.ps1
veritas-ide completions bash
veritas-ide completions zsh
veritas-ide completions fish
```

- Session imports do not overwrite existing sessions by default. Use `--id`, `--new-id`, or `--overwrite` to change that behavior. Deleted sessions move to `.veritas/trash`.
- Configuration exports and full backups redact API keys by default. Importing a redacted configuration preserves your existing local keys.
- Undo refuses to overwrite later manual edits unless you pass `--force`.
- Workspace settings live in `.veritas/config.toml`; global settings live in `%APPDATA%\VeritasIDE\config.toml` on Windows. The workspace configuration takes precedence.
- Session exports and backups contain your own conversations and project context. Review them before sharing them with anyone.

### Local model timeout

Local model requests time out after **300 seconds** (5 minutes) by default. Increase this value for slower hardware or larger models, or decrease it for faster hardware. The timeout must be a positive whole number of seconds.

```text
veritas-ide config get local.timeout_secs
veritas-ide config set local.timeout_secs 300
veritas-ide status
```

You can also edit the workspace `.veritas/config.toml` or the global `%APPDATA%\VeritasIDE\config.toml` on Windows (`$XDG_CONFIG_HOME/veritas-ide/config.toml` or `~/.config/veritas-ide/config.toml` on Unix):

```toml
[local]
timeout_secs = 300
```

To override the saved value temporarily, set `LOCAL_TIMEOUT_SECS` (PowerShell: `$env:LOCAL_TIMEOUT_SECS = "300"`). Precedence, highest first: `LOCAL_TIMEOUT_SECS`, an explicit `VERITAS_CONFIG` file, workspace configuration, global configuration, then the 300-second default. An explicit `VERITAS_CONFIG` file replaces both workspace and global files. Invalid environment overrides are ignored. `config get` shows the saved value; `veritas-ide status` shows the effective timeout, including any environment override.

Previously saved configuration files keep their stored timeout. If an older installation still uses 60 or 120 seconds, run `veritas-ide config set local.timeout_secs 300` to apply the new default.

### Interactive commands and shortcuts

Type `/help` in `veritas-ide repl` for the full list.

```text
/save  /export  /import  /clear  /sessions  /open  /rename  /search  /history
/model  /provider  /status  /setup  /privacy  /ci  /senior-dev  /escalate
/files  /read  /diff  /apply  /review  /undo  /context  /rules
/run  /fix  /git  /checkpoint  /templates  /mcp  /backup  /restore  /quit
```

| Shortcut | Action |
|---|---|
| Ctrl+S | Save session |
| Ctrl+E | Export Markdown |
| Ctrl+G or F1 | Help |
| Ctrl+T | Status |
| Ctrl+L | Clear screen |
| Ctrl+U | Clear input |
| Up / Down | Browse input history |

## License

Released under the [MIT License](LICENSE). Copyright (c) 2026 Shawn Churchel.
