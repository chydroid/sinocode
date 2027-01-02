<p align="center">
  <img src="resources/brand/app-icon.png" alt="SinoCode robot icon: domed head, two ear cups, two cyan eyes and an amber mouth, with two short legs" width="150" />
</p>

<h1 align="center">SinoCode</h1>

<p align="center">
  <strong>🚀 Fast. Stable. Powerful.</strong><br />
  An AI development framework with GUI and CLI (including TUI/REPL) — three development interfaces, compatible with the Claude Code plugin ecosystem and the MCP protocol
</p>

<p align="center">
  <a href="README.zh-CN.md">中文文档</a>
</p>

🟢 **Stable** | Current version `1.0.717`

## Why SinoCode

**One self-contained binary — no Electron, no bundled Chromium.** Measured on Windows x64 on 2026-12-14 with `cargo build --release`:

| Artifact | Size | What it is |
| --- | --- | --- |
| `sinocode.exe` | **30.5 MiB** | The whole CLI: TUI + REPL + headless + RPC + MCP server |
| `sino.exe` | 0.3 MiB | Short-alias launcher |
| GUI executable | 44.6 MiB | Tauri shell that reuses the OS WebView2 |
| Rust source | ~411k lines | 10 workspace crates |
| Tests | ~5,700 Rust tests + ~800 frontend cases | Unit / integration / e2e |

- **Small install, fast start.** The full CLI is a single ~30 MB executable that starts as an ordinary process spawn. Electron-based AI desktop apps typically ship 150–600 MB installers and pay a Chromium boot on every launch.
- **Low memory.** The CLI embeds no browser engine; the GUI reuses the WebView2 that ships with Windows instead of bundling Chromium.
- **Everything in-process.** Providers, tool executor, sandbox, session store, MCP client/server and the agent loop live in one binary — there are no sidecar services to install or supervise.
- **Small but deep.** 411k lines of Rust with ~5,700 tests, enforced by a strict wiring-contract gate (`check-wiring.ps1`, 177 contracts) and reproducible-dependency checks, keep a large surface honest.

## Key features

- **Multi-provider support**: OpenAI / Anthropic / DeepSeek / Qwen / Zhipu / ERNIE / MiMo / Ollama / LM Studio / custom OpenAI- and Anthropic-compatible endpoints; Chinese providers work out of the box.
- **Agent Loop state machine**: layered context compaction, checkpoints/rewind, timeout circuit breakers, automatic retry with exponential backoff. Post-tool checks, auditing and truncation all go through one shared implementation (`finalize_tool_call`); serial and parallel paths no longer have two sets of logic.
- **`script` sandbox scripting**: call other tools in batches inside a restricted sandbox and filter their results yourself — only the summary enters the model context. Model-visible tokens for N calls drop from O(N × output size) to O(1), so large outputs no longer fill the context before being truncated.
- **Tool system**: 6 core built-in tools (`read_file` / `edit_file` / `search_files` / `run_command` / `run_subagents_parallel` / `todo_write`) carry a full schema every turn; 32 additional **deferred, on-demand** tools (`script` / `web_search` / `web_fetch` / `read_tool_result` / `list_directory` / session history / memory / subagent control / `goal_*` / `job_*` / `terminal_*` / `worktree_*` / `ask_user` / `read_attachment` / MCP resources). Only a one-line index is kept in the system prompt; the executor loads a deferred tool the moment the model calls it by name. `write_file` is now an alias of `edit_file` (full-file overwrite via the `content` parameter). `sinocode tools` lists the always-loaded set.
- **@ context references**: `@file:path` / `@folder:dir` / `@symbol:name` / `@docs:keyword` / `@url:url` / `@skill:name` / `@session:id-prefix`, expanded before entering the context (session references are bounded, read-only and wrapped as untrusted history).
- **Accurate token counting**: word-level BPE approximation; ASCII grouped by word, CJK counted as 1.5 tokens per character.
- **Image offloading**: only the newest 4 images / 2 MB are inlined per request. Older images are moved out of context into a content-addressed attachment store (the placeholder carries an id, and `read_attachment` restores the original image). Long image-rich sessions no longer blow up the token budget.
- **Security sandbox**: domain allowlist (SSRF protection), path traversal checks, command allowlist, filesystem isolation and audit logs. **Sandbox tool callbacks and direct model calls share the same permission entry point** — there is no bypass. Tools that require user approval are rejected inside scripts instead of being silently executed.
- **Plugin ecosystem**: compatible with Claude Code Skills / Hooks / Subagents / Slash Commands (`.claude/`, `.mcp.json`, `AGENTS.md`).
- **Subagents**: multiple parallel batches and up to 3 levels of nesting; each subagent has its own context, MCP instance and permissions.
- **MCP health checks**: MCP server availability is checked before a tool call to avoid dead invocations.
- **Atomic batch edits**: `edit_file` accepts an `edits[]` list; every edit is matched against the original content, must be unique and non-overlapping, and all edits are written in one atomic pass once every match validates.
- **GUI message queue**: messages sent while the agent is running are queued and flushed in order; a manual stop button aborts the run, and the tab context menu can archive the conversation (or every tab to its left).
- **Mid-run steering**: send multiple follow-up messages while the agent is running; they are injected at safe points within the task. The input panel shows queued/sent status.
- **Session persistence**: JSON as the source of truth plus a SQLite metadata index; supports reconnecting and cross-session history.
- **CLI**: full-screen TUI, Headless mode for CI/CD, MCP Server mode, rustyline tab completion.
- **GUI desktop app**: Tauri + React + Monaco Editor, with a file tree, diff review, terminal, inline completions and session history.
- **Dreaming engine**: extracts long-term memory when a session ends.

### Built-in tools at a glance

Main tools other than `script` (`sinocode tools` lists the always-loaded set; the deferred pool is indexed in the system prompt):

| Category | Tools |
|----------|-------|
| Filesystem (core) | `read_file` (large files can be read in segments), `edit_file` (find/replace; full-file overwrite via `content`; `edits[]` batch is atomic), `search_files` (filename glob / ripgrep content search) |
| Command execution (core) | `run_command` (background execution and timeout-to-background; the receipt includes the OS PID and output log path; use `job_list` / `job_output` or `read_file` for progress and `job_kill` to stop) |
| Project management (core) | `todo_write` |
| Subagent dispatch (core) | `run_subagents_parallel` (parallel batches of explore / general / plan subagents) |
| Filesystem (on demand) | `list_directory` |
| Network (on demand) | `web_search`, `web_fetch` |
| Result recovery (on demand) | `read_tool_result` (page through a truncated/compacted result by `tool_call_id`) |
| Background jobs (on demand) | `job_list`, `job_output`, `job_kill` (list / read / terminate background commands; `job_kill` reaps the whole process tree) |
| Attachment recovery (on demand) | `read_attachment` (restore an original image removed by image offloading, using its 64-character id) |
| Subagent control (on demand) | `list_agents`, `send_message`, `wait_agent`, `interrupt_agent` (list / append instructions / wait / interrupt; messaging is supported in inline mode) |
| Goal management (on demand) | `create_goal`, `get_goal`, `update_goal` (share the same goal state as `/goal` and the Goal Gate) |
| Sandbox scripting (on demand) | `script` |
| Sessions (on demand) | `list_sessions`, `read_session_history` |
| Memory (on demand) | `memory_save`, `memory_search` |
| Terminal (on demand) | `terminal_open`, `terminal_send`, `terminal_read`, `terminal_signal`, `terminal_list`, `terminal_close` |
| Worktrees (on demand) | `enter_worktree`, `exit_worktree`, `worktree_list` |
| Interaction (on demand) | `ask_user` |
| MCP resources (on demand) | `list_mcp_resources`, `read_mcp_resource` |

> Tools marked "on demand" do not carry a full schema by default; only a one-line description is kept in the `<deferred_tools>` index of the system prompt. When the model calls one by name, the executor loads and runs it immediately, after which it stays available. This cut per-turn input tokens from roughly 9,300 to roughly 6,000 when the mechanism shipped in v1.0.440.

> Oversized tool results are capped (hard limit 512 KB), but the complete original text is kept locally and can be paged back with `read_tool_result` without rerunning the tool.

### Using `script`

```rhai
// Read several files in one batch; only the summary goes to the model
let a = tools.invoke("read_file", "{\"path\":\"a.txt\"}");
let b = tools.invoke("read_file", "{\"path\":\"b.txt\"}");

// Results are readable only in the second pass (two-phase: register, then collect)
if tools.result(a).contains("important") {
    sink.text_line(tools.result(a));
}
```

Key points:

- `tools.invoke(name, args_json)` **only registers** a call, it does not execute it; it returns a sequence number. The real result is read in the second pass with `tools.result(i)` and success is checked with `tools.ok(i)`. `args_json` must be valid JSON — normally the tool's parameter object (for example `{"path":"a.txt"}`), not an unquoted bare string.
- Output must be written with `sink.text(...)` / `sink.text_line(...)` (**the `sink.` prefix is required**).
- The sandbox has **no** filesystem, network, process, environment-variable, time or randomness APIs — all capabilities come from explicitly injected allowlisted functions.
- `tools.invoke` goes through **the same execution entry point as a direct model call**, so permission checks, path sandboxing and the command allowlist still apply. **The approval bar is not inside the script**: if a tool would require user confirmation under the current permission mode (for example `edit_file` in `strict` mode or with low-risk auto-approval disabled), the script **rejects it outright** and asks the caller to run that tool in the main conversation. It is never executed without approval.
- A script **cannot call itself recursively** (that would defeat resource limits). This is enforced both by the allowlist and by a per-call-chain depth counter.
- Pass data between calls with `store`:

  ```rhai
  store.set("files", ["a.txt", "b.txt"]);   // readable in this or later calls
  let list = store.load("files");          // a missing key returns (); compare with `== ()`
  store.remove("files");                   // delete
  store.keys();                            // list all keys
  ```

  `store` is **project-scoped** (isolated by working directory, so projects do not overwrite each other) and is **committed only when the script succeeds** — if a script fails midway, its writes are discarded. Persistence is enabled in all five entry points (CLI / GUI / headless / rpc / server), stored under `~/.sinocode/script_store/<project fingerprint>.json`, so multi-turn patterns such as "read the same file list in batches" survive process restarts. It is useful for passing target lists between scripts when processing a large directory in batches. Stated limits: **session-level isolation within a project is not implemented yet**; subagents running in the same process share the main executor's project store (they clone the same `Arc`), so their writes persist; only the separate `subagent-worker` process starts memory-only.
- Multiple calls to the same tool inside a script are **not treated as a Doom Loop** (that mechanism targets an agent spinning without progress, whereas repetition inside a script is explicit orchestration by the model); the executor's own same-call guard still applies to side-effecting calls. Permissions, path sandboxing, command allowlist and all other constraints still apply; approval-required tools are handled as described above (rejected inside the script, never silently executed).
- **Execution order is exactly the order written in the script**: consecutive read-only calls run concurrently for speed, but any call with side effects (file writes, commands) runs exclusively and is never reordered with its neighbours.
- The whole script call (including all tool executions) is bounded by a single `timeout_ms` **total budget**, not just the evaluation phase. When the budget is exhausted, remaining calls are aborted but **completed results are still returned** to the script, and the result carries a `budget_exhausted` flag — data is not silently dropped. The streaming scan in `tools.grep_lines` also stops early on the same deadline and reports `timed_out=true` (in that case `count` is a partial statistic, not a total).
- Additional limits apply: operation count, call-stack depth, array/string sizes and output budget. The operation budget is **cumulative for the whole call** (8 million by default) and is not multiplied by replay passes.
- When output exceeds the budget, only the head and tail are kept; **the middle bytes are discarded and cannot be recovered afterwards** — aggregate inside the script before emitting if you need the full data.


## Quick start

### Prerequisites

- Rust toolchain (stable, see [rust-toolchain.toml](rust-toolchain.toml))
- Node.js 18+ and npm (GUI only)

### Build from source

```bash
git clone https://gitee.com/chydroid/sinocode.git
cd sinocode

# CLI and all crates
cargo build --workspace

# GUI (frontend + Tauri backend), output under target/release/bundle/
cd gui && npm install && npm run tauri build
```

### Run

```bash
# Interactive CLI (TUI by default, `--repl` for classic REPL)
cargo run -p sinocode-cli

# `sino` is the short alias for the same TUI entry point
cargo run -p sinocode-cli --bin sino

# One-shot CLI (headless)
cargo run -p sinocode-cli -- -p "Explain src/main.rs"

# Resume the last session (reopens in the REPL)
cargo run -p sinocode-cli -- --resume last

# GUI development mode
cd gui && npm run tauri dev
```

### Installers

Every stable release publishes its installers exclusively on [GitHub Releases](https://github.com/chydroid/sinocode/releases) — built by GitHub Actions on every tag with the MSVC toolchain: Linux (amd64) and macOS (amd64 / arm64) tarballs, the Windows CLI (`sinocode-windows-amd64.exe.zip`), the `SinoCode_<version>_x64-setup.exe` NSIS installer and `SHA256SUMS.txt`.

The Gitee repository mirrors source code and tags only; release binaries are not uploaded there (a mainland-China download mirror will be provided separately).

CLI packages ship `sinocode.exe` (`sinocode` on Unix) plus the short alias `sino.exe` (`sino` on Unix); both executables start the TUI when launched without arguments.

### Tests

```bash
# All Rust tests
cargo test --workspace

# Strict lint
cargo clippy --workspace --all-targets -- -D warnings

# Frontend type check
cd gui && npm run typecheck
```

## CLI quick reference

| Subcommand | Description |
|------------|-------------|
| `config` | Configuration management (models, API keys, permissions, etc.) |
| `provider` | Provider management (add / remove / update / enable / disable) |
| `plugin` | Plugin management (Skills / MCP / Commands) |
| `session` | Session management (list / search across sessions / delete / export / import / tree / verify / trajectory) |
| `schedule` | Scheduled task management (driven by skills through `run_command`) |
| `trace` | Token trace inspection (requires `SINOCODE_TRACE_FULL=1`) |
| `eval` | Evaluation harness (including the `canary` smoke set) |
| `doctor` | Environment diagnostics |
| `hotkeys` | Show the effective TUI keymap (overrides and conflicts) |
| `models` | List available models |
| `tools` | List the always-loaded tools |
| `version` | Version information |
| `help` | Command help |
| `completions <shell>` | Generate a shell completion script |

Interactive mode supports 40+ built-in slash commands (`/help` for the full list) and custom commands from `.claude/commands/*.md`.

## Legacy data migration

User data from the previous product name is migrated automatically on first launch; no manual steps are needed. The Tauri / WebView2 application identifier is intentionally unchanged so login state and caches are preserved. See [CHANGELOG.md](CHANGELOG.md) for the rename history.

## Compatibility

- **Claude Code**: compatible with `.claude/skills/<name>/SKILL.md`, `.claude/commands/*.md`, `.claude/hooks/hooks.json`, `AGENTS.md`
- **MCP**: compatible with `.mcp.json` (the `mcpServers` field) and `.sinocode/mcp.json`; can expose tools as an MCP Server over stdio
- **Model APIs**: compatible with the OpenAI / Anthropic protocols; local models via Ollama / LM Studio

## Documentation

- [Changelog](CHANGELOG.md) — release notes for every version
- [Brand assets](resources/brand/brand-mark.svg) — vector source of the robot icon; [gen_brand.py](resources/brand/gen_brand.py) is the single geometric source. To change the icon, edit it and regenerate the full set (terminal grid / PNG / SVG / desktop icons)
- [JSON output contract](docs/json.md) — JSON / JSONL event shapes for `--output-format`, including `spawn_image` / `spawn_video` results
- [RPC protocol](docs/rpc.md) — `--mode rpc` bidirectional protocol, event conventions, and media model config/tools
- [SDK and embedding boundary](docs/sdk.md) — HTTP/SSE interfaces, current library-embedding state, and media tool registration
- [MCP conformance gate](docs/mcp-conformance.md) — offline conformance suite, baseline decisions and conditions for adopting the official suite
- [Model failover analysis](docs/model-failover-2026-11-30.md) — why a provider cooldown used to look like "model not found" and how routing now resolves it
- [Automatic model switch policy](docs/model-switch-policy.md) — the only two conditions that may switch models automatically (provider failure, 64 no-output iterations), and which stall guards now only stop
- [Main-loop gap analysis vs Pi/DSH](docs/pi-dsh-loop-gap-2026-12-26.md) — PrepareRequest gate coverage on the routed path and outcome-unknown tool placeholders, with excluded candidates
- [Configuration catalog](docs/config-catalog.md) — generated field-by-field guide for `config.toml` (from `sinocode config schema`; machine-readable twin at [docs/config-schema.json](docs/config-schema.json))
- [Security policy](SECURITY.md) — vulnerability reporting, data/permission boundaries and reproducible-dependency constraints

## License

[Apache License 2.0](LICENSE)
