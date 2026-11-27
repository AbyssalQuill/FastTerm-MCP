<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/cover-dark.png">
    <img src="assets/cover-light.png" width="100%" alt="FastTerm MCP">
  </picture>
</p>

<p align="center">
  <b>A warm, always-ready terminal for Claude Code and Codex on Windows.</b><br>
  Millisecond shell commands, batched search, and MCP servers that no longer hold up session start.
</p>

<p align="center">
  <img src="https://img.shields.io/badge/license-MIT-F5B800?style=flat-square" alt="MIT License">
  <img src="https://img.shields.io/badge/platform-Windows-15161A?style=flat-square" alt="Windows">
  <img src="https://img.shields.io/badge/runtime-Bun-15161A?style=flat-square" alt="Bun">
  <img src="https://img.shields.io/badge/works%20with-Claude%20Code-D97757?style=flat-square" alt="Claude Code">
  <img src="https://img.shields.io/badge/works%20with-Codex-15161A?style=flat-square" alt="Codex">
</p>

<p align="center">
  <a href="#benchmark">Benchmark</a> &middot;
  <a href="#quick-start">Quick start</a> &middot;
  <a href="#tools">Tools</a> &middot;
  <a href="#how-it-works">How it works</a> &middot;
  <a href="#install-switches">Install switches</a> &middot;
  <a href="#uninstall">Uninstall</a>
</p>

---

FastTerm keeps Git Bash and PowerShell running next to every session, so shell commands and
searches take milliseconds instead of a fresh shell each time, and slow MCP servers stop holding
up session start. No capability is removed: the built-in tools stay available as a fallback.

## Benchmark

Measured against a stock setup (built-in Bash / PowerShell / Grep / Glob):

| What | Stock | FastTerm | Speedup |
|---|---:|---:|---:|
| Bash command, shell side | 262 ms | **4 ms** | **+6,450%** |
| PowerShell command, shell side | 1,378 ms | **18 ms** | **+7,556%** |
| PowerShell call inside Claude | 1.40 s | **0.04 s** | **+3,400%** |
| Bash call inside Claude | 0.27 s | **0.04 s** | **+575%** |
| 3 Glob searches (one batched call) | 2.02 s | **0.20 s** | **+910%** |
| All 12 MCP servers connected | 28.6 s | **4.6 s** | **+522%** |

<sub>Speedup = (T<sub>stock</sub> / T<sub>fastterm</sub> − 1) × 100%.</sub>

## Quick start

Requirements: Windows, [Bun](https://bun.sh), [Git for Windows](https://git-scm.com),
[ripgrep](https://github.com/BurntSushi/ripgrep).
Optional: PowerShell 7, [RTK](https://github.com/rtk-ai/rtk) (condenses command output).

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 -InstallDeps
```

Then open a new Claude Code session. The MCP server `fastterm` starts with it, and its tools
appear as `mcp__fastterm__run`, `mcp__fastterm__grep`, and so on. Add `-Codex` to set up Codex too.

## Tools

| Tool | What it does |
|---|---|
| `run` | Run a command in the warm primary shell (state such as `cd` persists), or several in parallel via `commands`. Output is condensed by RTK when installed; `raw: true` skips that. |
| `grep` | ripgrep search with the built-in Grep's options; `queries` runs several searches in one call. |
| `glob` | File finder with the built-in Glob's semantics (newest first); `queries` batches patterns. |
| `outline` | Symbols with line numbers for ts/js/py/java/c/cpp/cs/go/rs/md/css/sh/ps1, so you read only what you need. |
| `tree` | Compact, gitignore-aware project overview. |

`run`, `grep`, and `glob` are marked always-load, so Claude can call them without a ToolSearch hop.

## How it works

```mermaid
flowchart LR
    client["Claude Code / Codex"]

    subgraph ft["fastterm MCP server"]
        primary["Warm primary shell<br/>Git Bash · PowerShell"]
        spares["Warm spare shells<br/>parallel batches"]
    end

    subgraph fb["fastboot proxy"]
        cache[("Cached initialize<br/>+ tools/list")]
    end

    slow["Slow MCP server<br/>Python / Node"]

    client -- "run · grep · glob" --> ft
    client -- "initialize · tools/list" --> fb
    fb -. "boots in background,<br/>then forwards calls" .-> slow
```

**Warm shells.** Each built-in shell call starts a new shell (Git Bash plus a profile snapshot, or
PowerShell). FastTerm reuses warm shells, so the shell side drops to a few milliseconds.

**No permission step.** Built-in Grep and Glob pay a ~150–270 ms permission step on every call.
MCP tools don't, and FastTerm can batch several searches into one call.

**fastboot.** A proxy that answers a slow MCP server's `initialize` and `tools/list` from cache
while the real server boots, so Python and Node servers no longer block session start. Once the
backend is up, its fresh tool list refreshes the cache; if it changed, the client receives
`notifications/tools/list_changed`. Run `bun fastboot/fbctl.ts warm` to build the caches ahead of
the first start. See [`fastboot/README.md`](fastboot/README.md).

## Install switches

| Switch | Effect |
|---|---|
| `-InstallDeps` | Install missing tools with winget (Bun, Git, ripgrep, PowerShell 7, RTK). |
| `-InstallDir <path>` | Where FastTerm lives (default `%USERPROFILE%\.local\fastterm`). |
| `-Codex` | Also set up Codex: register the MCP server in `~/.codex/config.toml`, add an `AGENTS.md` block, and apply `-Fastboot` there too. |
| `-Fastboot windows,autocad` | Wrap slow MCP servers with fastboot and warm their caches. |
| `-NoClaudeMd`, `-NoAgentsMd`, `-NoSettings` | Skip the CLAUDE.md block, the AGENTS.md block, or the settings env changes. |
| `-Force` | Reinstall over an existing install. |

### What the installer changes

Each file is backed up as `*.fastterm-bak-<time>` first, and `install-state.json` records the
previous values.

| File | Change |
|---|---|
| `~/.claude.json` | Registers the user-scope MCP server `fastterm` (`bun term/server.ts`). |
| `~/.claude/settings.json` → `env` | `MCP_SERVER_CONNECTION_BATCH_SIZE=16` (connect all MCP servers at once) and `USE_BUILTIN_RIPGREP=0` (built-in Grep uses the faster system ripgrep). |
| `~/.claude/CLAUDE.md` | A marked block telling Claude to prefer FastTerm (`templates/CLAUDE.md.snippet`). |
| RTK `config.toml` | Excludes `grep` from rewriting (`rtk grep` mangles brace regexes like `a{1,3}`). |
| With `-Codex` | `[mcp_servers.fastterm]` in `~/.codex/config.toml` and a block in `~/.codex/AGENTS.md`. |
| With `-Fastboot` | Wraps those servers (see [`fastboot/README.md`](fastboot/README.md)). |

## Uninstall

```powershell
powershell -ExecutionPolicy Bypass -File .\uninstall.ps1 -RemoveFiles
```

Restores every value the installer changed (verified byte-for-byte by `setup/sandbox_test.ps1`).

<details>
<summary><b>Files</b></summary>
<br>

| Path | Purpose |
|---|---|
| `install.ps1`, `uninstall.ps1` | Installer and uninstaller (Windows PowerShell 5.1 and PowerShell 7). |
| `setup/configure.ts` | Config changes behind the installer: `install`, `uninstall`, `status`. |
| `setup/sandbox_test.ps1` | Installs into a throwaway copy of given config files, checks, uninstalls, verifies restore. |
| `templates/` | CLAUDE.md / AGENTS.md blocks and the settings env used by the installer. |
| `term/server.ts` | The MCP server. Tool paths come from `PATH`; override with `TERM_GIT_ROOT`, `TERM_BASH`, `TERM_PWSH`, `TERM_RTK`, `TERM_RG`. |
| `term/test_client.ts`, `term/test_search.ts` | Smoke tests and micro benchmarks (`bun run test`). |
| `term/bench_baseline.sh`, `term/bench_perm_bisect.sh`, `term/mcp_startup.ts` | Benchmarks behind the table above. |
| `fastboot/fastboot.ts`, `fastboot/fbctl.ts` | The proxy and its CLI (`list`, `wrap`, `unwrap`, `warm`). |
| `assets/` | README cover (light and dark PNGs) and its HTML source, `cover.html`. |

</details>

## Notes

- FastTerm runs per session: each Claude Code (or Codex) session starts its own server with its
  own warm shells, and they exit with the session.
- Batch items in `run.commands` start in the primary shell's cwd but don't share its state.
- Like any MCP server, its tools are not subject to Claude Code's per-path permission rules, and in
  Codex they run outside Codex's sandbox. Keep the built-in shell for sandbox-dependent work.

## License

[MIT](LICENSE)
