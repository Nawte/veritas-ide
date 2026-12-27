# Installing Continual Intelligence Veritas IDE (Windows x64)

Veritas IDE is a free, open-source, local-first AI coding IDE built in Rust. It requires **no account**, sends **zero hidden telemetry**, and works offline with local models (LM Studio, Ollama, Jan, GPT4All, KoboldCpp, oobabooga/TabbyAPI, vLLM/LocalAI, llama.cpp) or in our Recommended Hybrid workflow.

## Recommended Hybrid Setup (Local Primary Programmer + Frontier COO / Senior Developer)

During setup (`veritas-ide setup`), **Option 1 (Hybrid — Recommended)** pairs:
- **Primary Programmer (Local Model, $0):** Auto-discovered across all 8 major free local LLM servers to handle everyday coding locally.
- **COO / Senior Developer (Frontier Model, optional):** Steps in only when you escalate via `/senior-dev` / `/escalate` or `veritas-ide escalate "..."` for architecture reviews, tough bugs, and polish (automatically recording lessons for your local programmer when CI Architecture is ON).

You can also choose **Local-only** (100% offline) or **Frontier-only**, and run `veritas-ide models --discover` (or `veritas-ide discover`) anytime to scan local LLM runners.

## Quick Install (Per-User, No Admin Needed)

1. Extract `veritas-ide-windows-x64.zip`.
2. Double-click **`install.cmd`** (or run `powershell -ExecutionPolicy Bypass -File .\install.ps1`).
3. The installer will:
   - Copy `veritas-ide.exe` to `%LOCALAPPDATA%\VeritasIDE\bin\veritas-ide.exe`
   - Add that folder to your User `PATH`
   - Generate PowerShell tab completions in `%LOCALAPPDATA%\VeritasIDE\completions\veritas-ide.ps1`
   - Add a **Veritas IDE** Start Menu shortcut
   - Launch **`veritas-ide setup --global`** so you can configure your Primary Programmer, optional Frontier COO/Senior Developer, and your privacy / data-sharing preference

## Privacy, Data Sharing & Curated Knowledge Pack API (Default: OFF)

- **Telemetry:** Permanently **OFF** (cannot be enabled).
- **Data Sharing OFF (Default):** Veritas IDE bypasses the Continual Intelligence architecture and does not contact the Curated Knowledge Pack API. With a local model, your work stays on your machine.
- **Data Sharing ON (Optional Opt-In):** Unlocks Veritas's built-in **7-layer Continual Intelligence stack** (Ethics & Morals Foundation, Comprehension, Local Memory Palace, Pattern Sovereignty, Metacognition, Fractal Compass, Cognitive Rated Context) inside the IDE.
- **Strict Minimal Data Boundary (When ON):** If a Curated Knowledge Pack API is connected, Veritas IDE sends it a background POST to `/v1/feedback` containing only `outcome`, a generic `reason`, `language`, and `version`. Lessons remain stored locally. With Data Sharing OFF, no feedback is sent. The optional Curated Knowledge Pack API receives only generic programming keywords to retrieve knowledge. **NO user details, NO source code, NO project content, NO file paths, NO prompts.** Frontier models or MCP servers you choose to use receive the context needed for those requests.
- **Curated Knowledge Pack API Pricing:** Start with a **7-day free trial with 100 free Curated Knowledge Pack API calls** before buying the **$10 one-time Starter Pack**. After the trial, the **$10 one-time Starter Pack** includes **$5 of Curated Knowledge Pack API credit (1,000 pulls)** — or **2,000 pulls (2x boost)** if opt-in Data Sharing is turned **ON**. [Buy the $10 Starter Pack](https://buy.stripe.com/dRm6oGdfwbuncLW4PcbMQ00). Stripe charges $10 immediately at checkout; the trial does not automatically charge you.
- Toggle anytime with:
  - `veritas-ide privacy data-sharing on`
  - `veritas-ide privacy data-sharing off`
  - or inside the REPL with `/privacy on` and `/privacy off`.

## Uninstall

Run `%LOCALAPPDATA%\VeritasIDE\uninstall.ps1` (pass `-PurgeConfig` to also delete `%APPDATA%\VeritasIDE`, or `-KeepConfig` to preserve your settings).
