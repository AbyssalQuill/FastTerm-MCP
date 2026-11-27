<p align="center">
  <img src="assets/cover.png" width="100%" alt="FastTerm MCP">
</p>

<p align="center">
  <b>A warm, always-ready terminal for Claude Code and Codex on Windows.</b><br>
  Millisecond shell commands, batched search, and MCP servers that no longer hold up session start.
</p>

<p align="center">
  <img src="https://img.shields.io/badge/license-MIT-F5B800?style=flat-square" alt="MIT License">
  <img src="https://img.shields.io/badge/platform-Windows-15161A?style=flat-square" alt="Windows">
  <img src="https://img.shields.io/badge/server-Rust-15161A?style=flat-square" alt="Rust server">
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

<p align="center">
  <img src="assets/benchmark.png" width="100%" alt="FastTerm 1.0.0 benchmark">
</p>

Measured on a Windows 11 machine with 12 logical CPUs on 27 Nov 2026; all figures are medians.

<details>
<summary><b>All numbers as text, and how to reproduce them</b></summary>

### Inside Claude Code

Time from tool call to tool result in the session transcript (Claude Code 2.1.330 with claude-haiku-5-5; three built-in sessions with project settings only, three FastTerm sessions):

| Tool call | Built-in | FastTerm 1.0.0 | Speedup |
|---|---:|---:|---:|
| Bash command | 252 ms | **22 ms** | **11×** |
| PowerShell command | 1,291 ms | **22 ms** | **59×** |
| Grep search | 385 ms | **37 ms** | **10×** |
| Glob search | 433 ms | **26 ms** | **17×** |
| Three globs | 3 calls | **1 call, 24 ms** | |
| First Bash call in a session | 1,818 ms | **73 ms** | **25×** |
| First PowerShell call in a session | 2,549 ms | **30 ms** | **85×** |

The shell itself takes 239–268 ms per built-in Bash call and 1,254–1,325 ms per built-in PowerShell call (a new shell each time), versus 0.60–0.72 ms and 1.29–1.49 ms in FastTerm's warm shells (per-session medians).

### MCP round trip

Local stdio, the two servers alternated; 15 runs, 7 for project-wide searches, 5 cold starts; ComfyUI checkout; grep returned identical paths from both:

| What | Bun prototype | FastTerm 1.0.0 | Speedup |
|---|---:|---:|---:|
| Cold start to handshake | 330.59 ms | **42.09 ms** | **7.9×** |
| Warm Bash command | 8.86 ms | **0.96 ms** | **9.2×** |
| Warm PowerShell command | 23.01 ms | **1.11 ms** | **21×** |
| Four Bash commands in parallel | 299.44 ms | **20.74 ms** | **14×** |
| Grep, whole project | 449.69 ms | **201.84 ms** | **2.2×** |
| Glob, whole project | 453.57 ms | **48.58 ms** | **9.3×** |
| Tree, whole project | 103.08 ms | **47.43 ms** | **2.2×** |
| Outline of one source file | 1.51 ms | **1.29 ms** | 1.2× |

### Large workloads

FastTerm 1.0.0 shares traversal for compatible batch searches and skips unrelated
subtrees when a glob starts with a literal directory. Search results reflect
the filesystem on each request. The Windows search pool defaults to two workers
per logical CPU, up to 24; `TERM_SEARCH_THREADS` overrides it.

FastTerm 1.0.0 on the `term/stress.py` fixture (32,832 files, 250.6 MiB), 4–7 measured runs per row after a warm-up round:

| Workload | Median | p95 |
|---|---:|---:|
| Four grep queries over 32,768 source files | 4.62 s | 4.65 s |
| Four glob patterns over the same project | 246 ms | 254 ms |
| Glob over all 32,768 source files | 244 ms | 252 ms |
| Glob scoped to one subdirectory | 22.0 ms | 25.2 ms |
| Grep over 122 MiB of text | 43.2 ms | 44.9 ms |
| Directory tree over 32,832 files | 88.6 ms | 93.7 ms |
| Grep over the ComfyUI checkout | 192 ms | 193 ms |
| 24 hashes of 8 MiB each through Bash | 2.41 s | 2.58 s |
| 128 independent Bash jobs in one batch | 5.81 s | 5.87 s |
| Bash captures and clips 64 MiB of stdout | 373 ms | 390 ms |

`term/stress.py` generates 32,768 small Python files and 64 large text files
(250.6 MiB total), then checks matches, output limits, and the digest of each
batch hash. It records medians, tail estimates, samples, and executable hashes.
Run it against a build; `--comfyui` and `--large-project` add real checkouts:

```powershell
python .\term\stress.py --baseline .\term\target\release\fastterm-rust.exe --json results.json
```

Pass `--candidate <exe>` to add a second build to compare against, alternating
the two; the server that runs first in each round has a small edge, so swap the
order before reading a difference. Pass `--candidate-native-hash` with the path to
`sha256sum.exe` to compare the same batch hashing workload through native `argv` and Bash.

### Reproduce

- `python .\term\bench_claude.py <repo> baseline` and `python .\term\bench_claude.py <repo> fastterm` (Inside Claude Code).
- `python .\term\verify.py --benchmark <ComfyUI root>` (MCP round trip; needs Bun for the prototype).
- `term/stress.py` (large workloads).
- The images are drawn from `assets/cover.html` and `assets/benchmark.html` with Edge headless.

</details>

## Quick start

Requirements: Windows, [Rust with Cargo and the Windows build prerequisites](https://rust-lang.org/tools/install/),
[Git for Windows](https://git-scm.com), and [Bun](https://bun.sh) for setup and fastboot.
Optional: PowerShell 7, [RTK](https://github.com/rtk-ai/rtk) (condenses command output),
and system ripgrep for Claude Code's built-in search.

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

For independent Windows executables, a `run.commands` item can use
`{"argv":["git","status","--short"],"cwd":"C:/path/to/repo"}`.
Each argument is passed literally, and timeouts terminate the process tree.
Shell scripts and pipelines use the existing `command` and `shell` fields.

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
PowerShell). FastTerm starts Bash and PowerShell a few seconds after launch, once the client's other
MCP servers have connected, and reuses them, so even the first call in a session usually finds a
warm shell and the shell side drops to about a millisecond. Bash takes its
commands over a loopback socket rather than a pipe: on Windows, Bash polls an idle pipe with growing
sleeps, so a command sent after a pause used to wait 8–11 ms before Bash noticed it. Set
`TERM_BASH_SOCKET=0` to use the pipe instead.

**No permission step.** Built-in Grep and Glob pay a ~150–270 ms permission step on every call.
MCP tools don't, and FastTerm can batch several searches into one call.

**fastboot.** A proxy that answers a slow MCP server's `initialize` and `tools/list` from cache
while the real server boots, so Python and Node servers no longer block session start. Once the
backend is up, its fresh tool list refreshes the cache; if it changed, the client receives
`notifications/tools/list_changed`. It declines the `server/discover` probe that newer clients send
first, so they fall back to the cached `initialize` at once. Run `bun fastboot/fbctl.ts warm` to
build the caches ahead of the first start. See [`fastboot/README.md`](fastboot/README.md). On the
test machine, all 12 MCP servers were connected 3.3 s into a session, down from 28.6 s before any of
these changes.

## Install switches

| Switch | Effect |
|---|---|
| `-InstallDeps` | Install missing tools with winget (Bun, Rustup, Git, ripgrep, PowerShell 7, RTK). |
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
| `~/.claude.json` | Registers the user-scope MCP server `fastterm` using the compiled Rust executable. |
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
| `term/src/` | The Rust MCP server. Shell paths can be overridden with `TERM_GIT_ROOT`, `TERM_BASH`, `TERM_PWSH`, and `TERM_RTK`. |
| `term/bench_claude.py` | Times built-in tools and FastTerm inside real Claude Code sessions. |
| `term/verify.py` | Compatibility tests plus the MCP round-trip benchmark against the Bun prototype. |
| `term/stress.py` | Large-workload benchmark. |
| `term/server.ts` and older test scripts | The Bun prototype and its benchmark helpers. |
| `fastboot/fastboot.ts`, `fastboot/fbctl.ts` | The proxy and its CLI (`list`, `wrap`, `unwrap`, `warm`). |
| `assets/` | README cover and benchmark image (PNG) and their HTML sources. |

</details>

## Notes

- FastTerm runs per session: each Claude Code (or Codex) session starts its own server with its
  own warm shells, and they exit with the session.
- Batch items in `run.commands` start in the primary shell's cwd but don't share its state.
- Like any MCP server, its tools are not subject to Claude Code's per-path permission rules, and in
  Codex they run outside Codex's sandbox. Keep the built-in shell for sandbox-dependent work.

## License

[MIT](LICENSE)
