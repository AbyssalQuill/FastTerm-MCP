<p align="center">
  <img src="assets/cover.png" width="100%" alt="FastTerm MCP">
</p>

<p align="center">
  <b>A warm, always-ready terminal for Claude Code and Codex on Windows.</b><br>
  Shell commands finish in about a millisecond, and slow MCP servers stop holding up the start of a session.
</p>

<p align="center">
  <img src="https://img.shields.io/badge/license-MIT-F5B800?style=flat-square" alt="MIT License">
  <img src="https://img.shields.io/badge/platform-Windows-15161A?style=flat-square" alt="Windows">
  <img src="https://img.shields.io/badge/server-Rust-15161A?style=flat-square" alt="Rust server">
  <img src="https://img.shields.io/badge/works%20with-Claude%20Code-D97757?style=flat-square" alt="Claude Code">
  <img src="https://img.shields.io/badge/works%20with-Codex-15161A?style=flat-square" alt="Codex">
</p>

<p align="center">
  <b>English</b> &nbsp;|&nbsp; <a href="README.zh-CN.md">简体中文</a>
</p>

<p align="center">
  <a href="#results">Results</a> &middot;
  <a href="#how-it-works">How it works</a> &middot;
  <a href="#quick-start">Quick start</a> &middot;
  <a href="#tools">Tools</a> &middot;
  <a href="#install-options">Install options</a> &middot;
  <a href="#uninstall">Uninstall</a>
</p>

---

On Windows, Claude Code starts a brand-new Git Bash or PowerShell process for every shell command
and throws it away afterwards. That costs about 260 ms for Bash and about 1,380 ms for
PowerShell, and it happens on every single call. FastTerm is an MCP server that keeps
both shells running for the whole session and hands your commands to them. Search works the same
way. It also ships fastboot, a small proxy that keeps slow MCP servers from holding up the start of
a session. The built-in tools stay where they are, so you can always fall back to them.

## Results

All numbers come from one Windows 11 machine with 12 logical CPUs, measured on 27 November 2026
with Claude Code 2.1.330. **Before** is the setup this project started from: the built-in Bash,
PowerShell, Grep, and Glob tools with nothing configured. It was measured once and is kept as a
fixed baseline, so every later release is compared against the same starting point. **Now** is
FastTerm 1.0.0 together with fastboot and the settings the installer applies. Every figure is a
median.

| At a glance | Before | Now | Faster by | Speedup |
|---|---:|---:|---:|---:|
| PowerShell command, shell side | 1,378 ms | **1.29 ms** | 1,068× | +106,722% |
| PowerShell call inside Claude Code | 1,400 ms | **22 ms** | 64× | +6,264% |
| Three Globs as one batched call | 2,020 ms | **24 ms** | 84× | +8,317% |
| All 12 MCP servers connected | 28,600 ms | **3,334 ms** | 8.6× | +758% |

### How the numbers are computed

Speed is the inverse of time, so the speedup is

```math
S = \left(\frac{T_0}{T_1} - 1\right) \times 100\%
```

where $T_0$ is the time before and $T_1$ the time now. Take the PowerShell row above: the shell used
to spend 1,378 ms on a command and now spends 1.29 ms, which gives
$`S = \left(\frac{1378}{1.29} - 1\right) \times 100\% = 106{,}722\%`$. In other words, it runs
1,068 times as fast.

For amounts rather than times, such as the size of command output, the tables show what was saved:

```math
R = \frac{N_0 - N_1}{N_0} \times 100\%
```

A tool call inside Claude Code is more than the command itself. Claude Code first decides whether
the call is allowed, and only then runs it:

```math
T = T_p + T_e
```

Here $T_p$ is the permission check and $T_e$ the execution. The debug log shows these medians:

| Tool | Permission check | Execution |
|---|---:|---:|
| Built-in Grep | 190 ms | 184 ms |
| Built-in Glob | 181 ms | 261 ms |
| Built-in Bash | 6.5 ms | 239 ms |
| FastTerm Bash | **2 ms** | **0.72 ms** |
| FastTerm PowerShell | **2 ms** | **1.29 ms** |
| FastTerm Grep | **1.5 ms** | **25 ms** |

The built-in search tools spend about 190 ms on the permission check alone, before ripgrep has
even started. MCP tools go through a much lighter check, so FastTerm gains on both sides: the work
itself is faster, and most of the overhead around it disappears.

### Commands inside Claude Code

Time from the tool call to the tool result, as recorded in the session transcript. Before is the
built-in Bash or PowerShell tool; now is FastTerm's `run`.

| Item | Before | Now | Faster by | Speedup |
|---|---:|---:|---:|---:|
| Bash command | 270 ms | **22 ms** | 12× | +1,127% |
| First Bash call in a session | 1,740 ms | **73 ms** | 24× | +2,284% |
| PowerShell command | 1,400 ms | **22 ms** | 64× | +6,264% |
| First PowerShell call in a session | 2,850 ms | **30 ms** | 95× | +9,400% |
| Five Bash commands as one batched call | 2,800 ms | **219 ms** | 13× | +1,179% |

The first call of a session used to be the slowest one, because the built-in Bash tool has to take
a snapshot of your shell profile before it can run anything. FastTerm starts its shells 2,500 ms
after launch, so by the time the model asks for its first command they are already waiting.

### Commands at the shell level

Only the time the shell itself spends on a command, without anything Claude Code does around it.

| Item | Before | Now | Faster by | Speedup |
|---|---:|---:|---:|---:|
| Bash command | 262 ms | **0.72 ms** | 364× | +36,289% |
| PowerShell command | 1,378 ms | **1.29 ms** | 1,068× | +106,722% |

### File search

FastTerm's `grep` and `glob` use the same ripgrep engine and the same options as the built-in tools.

| Item | Before | Now | Faster by | Speedup |
|---|---:|---:|---:|---:|
| Grep | 440 ms | **37 ms** | 12× | +1,089% |
| Three Greps as one batched call | 1,430 ms | **35 ms** | 41× | +3,986% |
| Glob | 650 ms | **26 ms** | 25× | +2,400% |
| Three Globs as one batched call | 2,020 ms | **24 ms** | 84× | +8,317% |

### MCP startup

From the start of the session until each server reports that it is connected.

| Item | Before | Now | Faster by | Speedup |
|---|---:|---:|---:|---:|
| All 12 servers connected | 28,600 ms | **3,334 ms** | 8.6× | +758% |
| `windows` (Python server) | 28,600 ms | **1,932 ms** | 15× | +1,380% |
| `windows` handshake on its own | 16,400 ms | **127 ms** | 129× | +12,813% |
| `playwright` | 24,800 ms | **2,133 ms** | 12× | +1,063% |
| `autocad` | 9,700 ms | **1,872 ms** | 5.2× | +418% |
| `rea` | 7,300 ms | **1,871 ms** | 3.9× | +290% |
| `vmware` | 10,700 ms | **3,334 ms** | 3.2× | +221% |

### Command output

With [RTK](https://github.com/rtk-ai/rtk) installed, `run` condenses noisy command output before the
model ever sees it.

| Item | Before | Now | Saving |
|---|---:|---:|---:|
| Size of command output (94 commands on this machine) | 100% | **56.3%** | 44% |

### Large workloads

These are absolute numbers for FastTerm 1.0.0 on its own, using a generated project of 32,832 files
(250.6 MiB). Each row is the median and the 95th percentile of 4 to 7 runs after a warm-up round.

| Workload | Median | p95 |
|---|---:|---:|
| Four Grep queries over 32,768 source files | **4,620 ms** | 4,647 ms |
| Four Glob patterns over the same project | **246 ms** | 254 ms |
| Glob over all 32,768 source files | **244 ms** | 252 ms |
| Glob scoped to one subdirectory | **22 ms** | 25 ms |
| Grep over 122 MiB of text | **43 ms** | 45 ms |
| Tree over 32,832 files | **89 ms** | 94 ms |
| Grep over a ComfyUI checkout | **192 ms** | 193 ms |
| 24 hashes of 8 MiB each through Bash | **2,408 ms** | 2,576 ms |
| 128 independent Bash jobs in one batch | **5,811 ms** | 5,871 ms |
| Bash captures and clips 64 MiB of output | **373 ms** | 390 ms |
| A short Bash command | **0.56 ms** | 0.65 ms |

<details>
<summary><b>How the numbers were measured, and how to reproduce them</b></summary>
<br>

Calls inside Claude Code are timed from the transcript, from each tool call to its result. For the
shell level, built-in tools are timed from `tool_dispatch` in Claude Code's debug log, and FastTerm
reports its own time to a hundredth of a millisecond. MCP startup comes from the connection times
in the `--debug-file` log, and the standalone `windows` handshake was measured directly against
fastboot.

The current numbers come from three Claude Code sessions driven by `claude-haiku-5-5`, with every
single-call row repeated 5 to 8 times per session. The before column is the fixed baseline. A fresh
run of the untouched built-in tools on the same day gave 252 ms, 1,291 ms, 384 ms, 433 ms for a Bash, PowerShell, Grep,
and Glob call. Glob came out faster than in the baseline that time, so its speedup above is on the
generous side. Some things don't change at all: the built-in Read tool was already fast at about
300 ms, and the model's own thinking time is unaffected.

FastTerm 1.0.0 replaced an earlier Bun prototype. Over local stdio, cold start went from 331 ms to
42 ms, and a warm Bash command from 8.86 ms to 0.96 ms.

```powershell
python .\term\bench_claude.py <repo> baseline     # built-in tools inside Claude Code
python .\term\bench_claude.py <repo> fastterm     # FastTerm inside Claude Code
python .\term\verify.py --benchmark <ComfyUI root>  # Rust server against the Bun prototype
python .\term\stress.py --baseline .\term\target\release\fastterm-rust.exe --json results.json
```

`stress.py` generates the large-workload project, checks every result, and records medians, tail
estimates, and the hash of the executable it ran. `--candidate <exe>` adds a second build and
alternates the two. Whichever server goes first in a round has a small edge, so run it again with
the order swapped before trusting a difference.

</details>

## How it works

```mermaid
flowchart LR
    client["Claude Code / Codex"]

    subgraph ft["fastterm MCP server"]
        primary["Warm primary shells<br/>Git Bash · PowerShell"]
        spares["Spare shells<br/>for parallel batches"]
        search["ripgrep libraries<br/>grep · glob · tree"]
    end

    subgraph fb["fastboot proxy"]
        cache[("Cached initialize<br/>+ tools/list")]
    end

    slow["Slow MCP server<br/>Python / Node"]

    client -- "run · grep · glob" --> ft
    client -- "initialize · tools/list" --> fb
    fb -. "starts it in the background,<br/>then forwards calls" .-> slow
```

**Why the built-in shell is slow.** Claude Code's Bash tool starts a new `bash.exe` for every call,
loads a snapshot of your profile into it, runs the command, and exits. Starting an MSYS2 program on
Windows is expensive in itself: before bash reads its first line, the runtime has to set up its own
POSIX world with shared memory, a process table, and path conversion, and the profile snapshot comes
on top of that. PowerShell is slower still, because the .NET runtime has to start and compile code
before it does anything useful. That is where the 262 ms and 1,378 ms in the tables come from.

**Warm shells.** FastTerm starts one Bash and one PowerShell process per session and keeps them
alive. Bash runs each command with `eval` at the top level, so `cd`, variables, and functions carry
over to the next call. When the command is done, Bash prints a marker line with the exit code and
the working directory, and the server reads output up to that line. PowerShell runs a small resident
worker, `pwsh_worker.ps1`, which takes base64-encoded commands. Batched `commands` leave the main
shell alone. Each one gets its own shell from a pool of spares that refills in the background, so a
batch runs in parallel and can't leave state behind.

**Getting Bash to notice a command quickly.** For a while, warm Bash still cost 4 to 14 ms inside
Claude Code, even though the same command took 0.3 ms in a tight loop. The cause turned out to be how
MSYS2 reads a pipe that a native program created. It can't simply block until data arrives, so it
looks, sleeps, and looks again, and the sleeps get longer the longer the pipe stays empty. Claude Code
always pauses before a command while the model thinks, so every command waited 8 to 11 ms just to be
noticed. Sockets don't have this problem, because MSYS2 waits on them with a real Windows event. The
server therefore listens on 127.0.0.1, has Bash connect back through its built-in `/dev/tcp`, checks
a random token, and sends commands over that connection. Where `/dev/tcp` isn't available, the shell
keeps using the pipe without complaint, and `TERM_BASH_SOCKET=0` forces that.

**Starting early, but not too early.** Starting the shells the moment the server launched made every
other MCP server in the session connect about 800 ms later, since they all compete for the CPU right
then. FastTerm now waits 2,500 ms, or until the first command arrives, before it starts Bash and
PowerShell. It also runs one throwaway PowerShell command so the first real one finds the compiler
warm.

**Search without a shell.** `grep` and `glob` never start ripgrep as a program. The server links
ripgrep's own libraries (`grep-searcher`, `ignore`) and walks the tree with a thread pool. When
several queries share a root, one walk answers all of them. Results honor `.gitignore` just like the
built-in tools, and a pattern that starts with a literal directory only walks that directory.

**fastboot.** Plenty of MCP servers are Python or Node programs that need several seconds just to
import their dependencies, and Claude Code waits for them while a session starts. fastboot sits in
front of such a server. It answers `initialize` and `tools/list` from a cache, starts the real server
in the background, and forwards everything else once that server is ready. If the fresh tool list
differs from the cached one, the client receives `notifications/tools/list_changed`. Newer Claude
Code versions open with a `server/discover` probe, which fastboot declines right away so the client
falls back to the cached handshake instead of waiting for the backend. Run
`bun fastboot/fbctl.ts warm` to fill the caches before the first session. There is more in
[`fastboot/README.md`](fastboot/README.md).

**Two settings.** The installer sets `MCP_SERVER_CONNECTION_BATCH_SIZE=16`, so Claude Code connects to
all MCP servers at once instead of a few at a time. It also sets `USE_BUILTIN_RIPGREP=0`, which makes
the built-in Grep use the faster system ripgrep.

## Quick start

You need Windows, [Rust with Cargo and the Windows build prerequisites](https://rust-lang.org/tools/install/),
[Git for Windows](https://git-scm.com), and [Bun](https://bun.sh), which runs the installer and
fastboot. PowerShell 7, [RTK](https://github.com/rtk-ai/rtk), and a system ripgrep for Claude Code's
built-in search are optional.

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 -InstallDeps
```

Open a new Claude Code session afterwards. The MCP server `fastterm` starts with it, and its tools
show up as `mcp__fastterm__run`, `mcp__fastterm__grep`, and so on. Add `-Codex` to set up Codex as
well.

## Tools

| Tool | What it does |
|---|---|
| `run` | Runs a command in the warm primary shell, where state such as `cd` persists, or several commands in parallel through `commands`. Output is condensed by RTK when it is installed; `raw: true` skips that. |
| `grep` | Searches with ripgrep, taking the same options as the built-in Grep. `queries` runs several searches in one call. |
| `glob` | Finds files with the built-in Glob's semantics, newest first. `queries` batches patterns. |
| `outline` | Lists symbols with line numbers for ts, js, py, java, c, cpp, cs, go, rs, md, css, sh, and ps1, so you only read the part you need. |
| `tree` | Gives a compact, gitignore-aware overview of a project. |

A `run.commands` item can also start a Windows program directly:
`{"argv":["git","status","--short"],"cwd":"C:/path/to/repo"}`. Each argument is passed as is, and a
timeout ends the whole process tree. Scripts and pipelines keep using the `command` and `shell`
fields.

`run`, `grep`, and `glob` are marked always-load, so Claude can call them without a ToolSearch round
trip first.

## Install options

| Switch | Effect |
|---|---|
| `-InstallDeps` | Installs missing tools with winget: Bun, Rustup, Git, ripgrep, PowerShell 7, and RTK. |
| `-InstallDir <path>` | Where FastTerm lives. The default is `%USERPROFILE%\.local\fastterm`. |
| `-Codex` | Sets up Codex too. It registers the server in `~/.codex/config.toml`, adds a block to `AGENTS.md`, and applies `-Fastboot` there as well. |
| `-Fastboot windows,autocad` | Puts fastboot in front of the named MCP servers and warms their caches. |
| `-NoClaudeMd`, `-NoAgentsMd`, `-NoSettings` | Skips the CLAUDE.md block, the AGENTS.md block, or the settings changes. |
| `-Force` | Reinstalls over an existing installation. |

### What the installer changes

Every file is backed up as `*.fastterm-bak-<time>` before it is touched, and `install-state.json`
keeps the previous values.

| File | Change |
|---|---|
| `~/.claude.json` | Registers the user-scope MCP server `fastterm`, pointing at the compiled Rust executable. |
| `~/.claude/settings.json` → `env` | Sets `MCP_SERVER_CONNECTION_BATCH_SIZE=16` and `USE_BUILTIN_RIPGREP=0`. |
| `~/.claude/CLAUDE.md` | Adds a marked block that tells Claude to prefer FastTerm (`templates/CLAUDE.md.snippet`). |
| RTK `config.toml` | Keeps `grep` out of RTK's rewrites, because `rtk grep` mangles brace regexes like `a{1,3}`. |
| With `-Codex` | Adds `[mcp_servers.fastterm]` to `~/.codex/config.toml` and a block to `~/.codex/AGENTS.md`. |
| With `-Fastboot` | Wraps the named servers; see [`fastboot/README.md`](fastboot/README.md). |

## Uninstall

```powershell
powershell -ExecutionPolicy Bypass -File .\uninstall.ps1 -RemoveFiles
```

This restores every value the installer changed. `setup/sandbox_test.ps1` checks that byte for byte.

<details>
<summary><b>Files</b></summary>
<br>

| Path | Purpose |
|---|---|
| `install.ps1`, `uninstall.ps1` | Installer and uninstaller, for Windows PowerShell 5.1 and PowerShell 7. |
| `setup/configure.ts` | The config changes behind the installer: `install`, `uninstall`, `status`. |
| `setup/sandbox_test.ps1` | Installs into a throwaway copy of the given config files, checks the result, uninstalls, and verifies the restore. |
| `templates/` | The CLAUDE.md and AGENTS.md blocks and the settings the installer writes. |
| `term/src/` | The Rust MCP server. `TERM_GIT_ROOT`, `TERM_BASH`, `TERM_PWSH`, `TERM_RTK`, and `TERM_BASH_SOCKET` override its defaults. |
| `term/bench_claude.py` | Times built-in tools and FastTerm inside real Claude Code sessions. |
| `term/verify.py` | Compatibility tests, plus the stdio benchmark against the Bun prototype. |
| `term/stress.py` | The large-workload benchmark. |
| `term/server.ts` and older test scripts | The Bun prototype and its helpers. |
| `fastboot/fastboot.ts`, `fastboot/fbctl.ts` | The proxy and its CLI (`list`, `wrap`, `unwrap`, `warm`). |
| `assets/` | The README cover and its HTML source. |

</details>

## Notes

- Each Claude Code or Codex session starts its own FastTerm server with its own shells, and they all
  exit when the session ends.
- Batch items in `run.commands` start in the primary shell's working directory but don't share its
  state.
- Like any MCP server, FastTerm is not covered by Claude Code's per-path permission rules, and in
  Codex it runs outside the sandbox. Use the built-in shell for anything that depends on the sandbox.

## License

[MIT](LICENSE)
