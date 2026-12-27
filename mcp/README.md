# Optional MCP servers

## REA

REA (Reverse Engineer Anything) is an open-source MCP server for local software and binary analysis. Veritas IDE includes a built-in preset that is **off by default**. Veritas IDE does not bundle REA or its analysis tools.

Prerequisite: [Node.js](https://nodejs.org/), which includes `npx`. REA `7.1.0` requires Node.js `^22.23.4`, `^24.22.1`, or `>=26.12.1`. Check your installation with `node --version` and `npx --version`. The first connection downloads `rea-agents@7.1.0` from npm, so it needs internet access. Some analysis features also require separate tools; see the REA documentation.

From your project folder:

```text
veritas-ide mcp presets
veritas-ide mcp enable rea
veritas-ide mcp list
veritas-ide mcp tools
veritas-ide mcp disable rea
```

`mcp enable rea` writes to the workspace `.veritas/config.toml`. Add `--global` to use your global user configuration (`%APPDATA%\VeritasIDE\config.toml` on Windows). Workspace configuration takes precedence over global configuration.

Restart Veritas IDE after changing MCP settings. To allow the coding agent to call MCP tools, start it with `--allow-mcp` or set `VERITAS_ALLOW_MCP=1`. Only analyze software you own or are authorized to inspect.

### Manual configuration

Add this to `.veritas/config.toml`, or to the global configuration:

```toml
[[mcp_servers]]
name = "rea"
transport = "stdio"
command = "npx"
args = ["-y", "rea-agents@7.1.0", "mcp"]
```

Set `enabled = false` in that entry to disable it. Entries without an `enabled` field are enabled.

[rea-mcp.example.json](rea-mcp.example.json) contains the equivalent standard MCP JSON configuration for other MCP clients. Veritas IDE itself uses the TOML format above.

### Attribution

REA is developed by the [morluto/rea](https://github.com/morluto/rea) project ([rea.tools](https://rea.tools)) and is available under the MIT license. This preset uses `rea-agents@7.1.0`.

MIT License

Copyright (c) 2026 morluto

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
