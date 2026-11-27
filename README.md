<p align="center">
  <img src="assets/cover.png" width="100%" alt="FastTerm MCP">
</p>

<p align="center">
  <img src="https://img.shields.io/badge/license-MIT-F5B800?style=flat-square" alt="MIT License">
  <img src="https://img.shields.io/badge/platform-Windows-15161A?style=flat-square" alt="Windows">
  <img src="https://img.shields.io/badge/server-Rust-15161A?style=flat-square" alt="Rust server">
  <img src="https://img.shields.io/badge/works%20with-Claude%20Code-D97757?style=flat-square" alt="Claude Code">
  <img src="https://img.shields.io/badge/works%20with-Codex-15161A?style=flat-square" alt="Codex">
</p>

<details>
<summary><b>简体中文</b>（点击展开中文版）</summary>

<p align="center">
  <b>给 Windows 上的 Claude Code 和 Codex 准备的常驻终端。</b><br>
  shell 命令在常驻进程里一毫秒左右就能跑完，启动慢的 MCP 服务也不会再拖住会话开头。
</p>

<p align="center">
  <a href="#实测结果">实测结果</a> &middot;
  <a href="#技术原理">技术原理</a> &middot;
  <a href="#快速开始">快速开始</a> &middot;
  <a href="#工具">工具</a> &middot;
  <a href="#安装选项">安装选项</a> &middot;
  <a href="#卸载">卸载</a>
</p>

---

在 Windows 上，Claude Code 每执行一条 shell 命令都要新开一个 Git Bash 或 PowerShell 进程，用完就扔掉。Bash 每次大约要 260 ms，PowerShell 要 1,380 ms 左右，而且每次调用都得重来一遍。FastTerm 是一个 MCP 服务器，它在整个会话期间把这两个 shell 一直开着，你的命令直接交给它们执行，搜索也是同样的思路。它还附带一个叫 fastboot 的小代理，专门对付那些启动很慢的 MCP 服务，免得它们拖住会话开头。内置工具一个都没有去掉，需要的时候照样可以用。

## 实测结果

下面的数据都来自同一台 Windows 11 电脑（12 个逻辑处理器），2026 年 11 月 27 日用 Claude Code 2.1.330 测得。**最初状态**是这个项目开始前的样子，也就是什么都没配置的内置 Bash、PowerShell、Grep 和 Glob。这组数据只测一次，之后一直作为固定基准，以后每个版本都拿它来比。**现在**是 FastTerm 1.0.0 加上 fastboot 和安装器写入的设置。表里的数字都是中位数。

| 一览 | 最初状态 | 现在 | 倍数 | 提速 |
|---|---:|---:|---:|---:|
| PowerShell 每条命令（shell 层） | 1,378 ms | **1.29 ms** | 1,068× | +106,722% |
| Claude 里调用一次 PowerShell | 1,400 ms | **22 ms** | 64× | +6,264% |
| 三次 Glob 合成一次批量调用 | 2,020 ms | **24 ms** | 84× | +8,317% |
| 12 个 MCP 服务全部连上 | 28,600 ms | **3,334 ms** | 8.6× | +758% |

### 怎么算的

耗时越短速度越快，两者成反比，所以提速按下面的式子计算：

```math
S = \left(\frac{T_0}{T_1} - 1\right) \times 100\%
```

其中 $T_0$ 是最初状态的耗时，现在的耗时记作 $T_1$。拿上表 PowerShell 那一行来说，shell 执行一条命令原来要 1,378 ms，现在只要 1.29 ms，代入得 $`S = \left(\frac{1378}{1.29} - 1\right) \times 100\% = 106{,}722\%`$，也就是说速度是原来的 1,068 倍。

命令输出大小这类“量”的指标不看速度，而是看省下了多少：

```math
R = \frac{N_0 - N_1}{N_0} \times 100\%
```

在 Claude Code 里，一次工具调用并不只是执行命令本身。Claude Code 会先判断这次调用是否允许，然后才去执行：

```math
T = T_p + T_e
```

其中 $T_p$ 是权限判定的耗时，执行的耗时记作 $T_e$。调试日志里这两部分的中位数如下：

| 工具 | 权限判定 | 执行 |
|---|---:|---:|
| 内置 Grep | 190 ms | 184 ms |
| 内置 Glob | 181 ms | 261 ms |
| 内置 Bash | 6.5 ms | 239 ms |
| FastTerm Bash | **2 ms** | **0.72 ms** |
| FastTerm PowerShell | **2 ms** | **1.29 ms** |
| FastTerm Grep | **1.5 ms** | **25 ms** |

内置的搜索工具光是权限判定就要 190 ms 左右，这时 ripgrep 还没开始干活。MCP 工具走的检查要轻得多，所以 FastTerm 两头都占了便宜：命令本身跑得更快，围绕它的那些开销也基本没有了。

### Claude 里每次调用

从发起工具调用到拿到结果的时间，取自会话记录。最初状态用的是内置的 Bash 或 PowerShell 工具，现在用的是 FastTerm 的 `run`。

| 项目 | 最初状态 | 现在 | 倍数 | 提速 |
|---|---:|---:|---:|---:|
| Bash 单条命令 | 270 ms | **22 ms** | 12× | +1,127% |
| 会话里第一条 Bash | 1,740 ms | **73 ms** | 24× | +2,284% |
| PowerShell 单条命令 | 1,400 ms | **22 ms** | 64× | +6,264% |
| 会话里第一条 PowerShell | 2,850 ms | **30 ms** | 95× | +9,400% |
| 5 条 Bash 命令合成一次批量调用 | 2,800 ms | **219 ms** | 13× | +1,179% |

会话里的第一条命令以前是最慢的，因为内置 Bash 工具得先给你的 shell 配置拍一份快照才能开工。FastTerm 在启动 2,500 ms 后就把 shell 准备好了，等模型想好第一条命令时，它们早就在那儿等着了。

### shell 层

只算 shell 自己执行命令花的时间，不包括 Claude Code 在外面做的那些事。

| 项目 | 最初状态 | 现在 | 倍数 | 提速 |
|---|---:|---:|---:|---:|
| Bash 每条命令 | 262 ms | **0.72 ms** | 364× | +36,289% |
| PowerShell 每条命令 | 1,378 ms | **1.29 ms** | 1,068× | +106,722% |

### 搜索文件

FastTerm 的 `grep` 和 `glob` 用的是同一个 ripgrep 引擎，参数也和内置工具一致。

| 项目 | 最初状态 | 现在 | 倍数 | 提速 |
|---|---:|---:|---:|---:|
| Grep 单次 | 440 ms | **37 ms** | 12× | +1,089% |
| 3 次 Grep 合成一次批量调用 | 1,430 ms | **35 ms** | 41× | +3,986% |
| Glob 单次 | 650 ms | **26 ms** | 25× | +2,400% |
| 3 次 Glob 合成一次批量调用 | 2,020 ms | **24 ms** | 84× | +8,317% |

### MCP 启动

从会话开始算起，到每个服务报告连接成功为止。

| 项目 | 最初状态 | 现在 | 倍数 | 提速 |
|---|---:|---:|---:|---:|
| 12 个服务全部连上 | 28,600 ms | **3,334 ms** | 8.6× | +758% |
| `windows`（Python 服务） | 28,600 ms | **1,932 ms** | 15× | +1,380% |
| `windows` 单独握手 | 16,400 ms | **127 ms** | 129× | +12,813% |
| `playwright` | 24,800 ms | **2,133 ms** | 12× | +1,063% |
| `autocad` | 9,700 ms | **1,872 ms** | 5.2× | +418% |
| `rea` | 7,300 ms | **1,871 ms** | 3.9× | +290% |
| `vmware` | 10,700 ms | **3,334 ms** | 3.2× | +221% |

### 命令输出

装了 [RTK](https://github.com/rtk-ai/rtk) 的话，`run` 会先把啰嗦的命令输出压缩一遍，再交给模型。

| 项目 | 最初状态 | 现在 | 节省 |
|---|---:|---:|---:|
| 命令输出大小（本机累计 94 条命令） | 100% | **56.3%** | 44% |

### 大项目压测

这一组是 FastTerm 1.0.0 自己的绝对数字，测试项目由脚本生成，共 32,832 个文件、250.6 MiB。每一行先预热一轮，再取 4 到 7 轮的中位数和 95 分位数。

| 场景 | 中位数 | p95 |
|---|---:|---:|
| 4 条 Grep，32,768 个源码文件 | **4,620 ms** | 4,647 ms |
| 4 个 Glob，同一项目 | **246 ms** | 254 ms |
| Glob 全部 32,768 个源码文件 | **244 ms** | 252 ms |
| Glob 限定在一个子目录 | **22 ms** | 25 ms |
| Grep 122 MiB 文本 | **43 ms** | 45 ms |
| Tree，32,832 个文件 | **89 ms** | 94 ms |
| Grep 一个 ComfyUI 仓库 | **192 ms** | 193 ms |
| Bash 计算 24 个 8 MiB 文件的哈希 | **2,408 ms** | 2,576 ms |
| 一次批量跑 128 个独立 Bash 任务 | **5,811 ms** | 5,871 ms |
| Bash 捕获并截断 64 MiB 输出 | **373 ms** | 390 ms |
| 一条短 Bash 命令 | **0.56 ms** | 0.65 ms |

<details>
<summary><b>测量方法和复现步骤</b></summary>
<br>

Claude 里的调用耗时取自会话记录，从每次工具调用算到它的结果。shell 层的数字里，内置工具取 Claude Code 调试日志里 `tool_dispatch` 的执行耗时，FastTerm 则用它自己报告的耗时，精确到 0.01 ms。MCP 启动取自 `--debug-file` 日志里各服务的连接耗时，`windows` 的单独握手是直接对 fastboot 测的。

现在这一列来自三个 Claude Code 会话，由 `claude-haiku-5-5` 驱动，单次调用的每一项在每个会话里重复 5 到 8 次。最初状态那一列是固定基准。同一天又把什么都没改的内置工具测了一遍，Bash、PowerShell、Grep 和 Glob 的单次调用分别是 252 ms, 1,291 ms, 384 ms, 433 ms。其中 Glob 这次比基准快不少，所以上面 Glob 的提速数字偏乐观一些。也有一些东西完全不受影响：内置的 Read 工具本来就快，大约 300 ms；模型自己思考的时间也不会变。

FastTerm 1.0.0 取代了早先的 Bun 原型。在本地 stdio 上，冷启动从 331 ms 降到 42 ms，常驻 Bash 执行一条命令从 8.86 ms 降到 0.96 ms。

```powershell
python .\term\bench_claude.py <repo> baseline     # Claude 里的内置工具
python .\term\bench_claude.py <repo> fastterm     # Claude 里的 FastTerm
python .\term\verify.py --benchmark <ComfyUI root>  # Rust 服务器和 Bun 原型对比
python .\term\stress.py --baseline .\term\target\release\fastterm-rust.exe --json results.json
```

`stress.py` 会生成大项目压测用的项目，逐项核对结果，并记录中位数、尾部估计和所测程序的哈希。用 `--candidate <exe>` 可以再加一个版本，两边交替测。每一轮先跑的那个会稍占便宜，所以看到差距时，最好把顺序对调再测一次。

</details>

## 技术原理

```mermaid
flowchart LR
    client["Claude Code / Codex"]

    subgraph ft["fastterm MCP 服务器"]
        primary["常驻主 shell<br/>Git Bash · PowerShell"]
        spares["备用 shell<br/>用于并行批量"]
        search["ripgrep 库<br/>grep · glob · tree"]
    end

    subgraph fb["fastboot 代理"]
        cache[("缓存的 initialize<br/>+ tools/list")]
    end

    slow["启动慢的 MCP 服务<br/>Python / Node"]

    client -- "run · grep · glob" --> ft
    client -- "initialize · tools/list" --> fb
    fb -. "在后台启动它，<br/>就绪后转发调用" .-> slow
```

**内置 shell 为什么慢。** Claude Code 的 Bash 工具每次调用都会启动一个新的 `bash.exe`，把你的配置快照加载进去，跑完命令就退出。在 Windows 上启动一个 MSYS2 程序本身就不便宜：bash 读到第一行之前，运行库得先搭起自己那一套 POSIX 环境，包括共享内存、进程表和路径转换，配置快照还要在这之上再花一段时间。PowerShell 更慢，因为 .NET 运行时要先启动，还要现场编译代码，之后才能干正事。表里的 262 ms 和 1,378 ms 就是这么来的。

**常驻 shell。** FastTerm 在每个会话里各开一个 Bash 和一个 PowerShell 进程，并让它们一直活着。Bash 在顶层用 `eval` 执行每条命令，所以 `cd`、变量和函数都能留到下一次调用。命令跑完后，Bash 会打印一行带退出码和当前目录的标记，服务器读到这一行就知道输出到头了。PowerShell 那边跑着一个常驻的小脚本 `pwsh_worker.ps1`，接收 base64 编码的命令。批量的 `commands` 不碰主 shell，每条命令从一个在后台自动补充的备用池里各领一个 shell，因此整批可以并行执行，也不会把状态留下来。

**让 Bash 尽快看到新命令。** 有一阵子，Claude Code 里的常驻 Bash 每条命令还要 4 到 14 ms，可同样的命令在连续压测里只要 0.3 ms。查了一阵才发现，问题出在 MSYS2 读取原生程序所建管道的方式上。它没法一直等到数据到来，只能看一眼、睡一会儿、再看一眼，而且管道空得越久，每次睡得越久。Claude Code 发命令之前总要先等模型想一会儿，所以每条命令光是被 Bash 发现就要多等 8 到 11 ms。socket 没有这个毛病，因为 MSYS2 等待 socket 时用的是真正的 Windows 事件。于是服务器现在会在 127.0.0.1 上开一个监听端口，让 Bash 通过它自带的 `/dev/tcp` 连回来，核对一个随机令牌之后，命令就都走这条连接。万一 `/dev/tcp` 用不了，shell 会继续用管道，不会报错；设置 `TERM_BASH_SOCKET=0` 也可以强制走管道。

**早点启动，但别太早。** 最初的做法是服务器一启动就把 shell 也启动起来，结果同一会话里其他 MCP 服务的连接全都晚了大约 800 ms，因为大家都在那一刻抢 CPU。现在 FastTerm 会先等 2,500 ms，或者等到第一条命令到来，再启动 Bash 和 PowerShell。它还会让 PowerShell 先跑一条无关紧要的命令，这样第一条真正的命令到来时，编译器已经热好了。

**搜索不用开 shell。** `grep` 和 `glob` 根本不会去启动 ripgrep 程序。服务器直接链接了 ripgrep 自己的库（`grep-searcher`、`ignore`），用线程池遍历目录。如果几个查询的根目录相同，一次遍历就能把它们全部答完。结果和内置工具一样遵守 `.gitignore`；模式如果以一个具体的目录开头，就只遍历那个目录。

**fastboot。** 不少 MCP 服务是用 Python 或 Node 写的，光是导入依赖就要好几秒，而 Claude Code 在会话开始时会等着它们。fastboot 就挡在这类服务前面：`initialize` 和 `tools/list` 直接用缓存回答，真正的服务在后台启动，等它就绪后，其余请求再转发过去。如果新拿到的工具列表和缓存里的不一样，客户端会收到 `notifications/tools/list_changed`。新版 Claude Code 连接时会先发一个 `server/discover` 探测，fastboot 会马上回绝它，客户端于是直接退回到带缓存的握手，不必等后端。第一次使用前，可以先跑 `bun fastboot/fbctl.ts warm` 把缓存填好。更多细节见 [`fastboot/README.md`](fastboot/README.md)。

**两项设置。** 安装器会把 `MCP_SERVER_CONNECTION_BATCH_SIZE` 设为 16，让 Claude Code 同时连接所有 MCP 服务，而不是几个几个地连。它还会把 `USE_BUILTIN_RIPGREP` 设为 0，让内置的 Grep 改用更快的系统 ripgrep。

## 快速开始

需要 Windows、[Rust（含 Cargo 和 Windows 编译环境）](https://rust-lang.org/tools/install/)、[Git for Windows](https://git-scm.com)，以及用来运行安装器和 fastboot 的 [Bun](https://bun.sh)。PowerShell 7、[RTK](https://github.com/rtk-ai/rtk) 和给 Claude Code 内置搜索用的系统 ripgrep 都是可选的。

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 -InstallDeps
```

装好后新开一个 Claude Code 会话，MCP 服务器 `fastterm` 会跟着启动，工具名是 `mcp__fastterm__run`、`mcp__fastterm__grep` 这些。加上 `-Codex` 可以把 Codex 也一起配好。

## 工具

| 工具 | 作用 |
|---|---|
| `run` | 在常驻的主 shell 里执行命令，`cd` 之类的状态会保留下来；也可以通过 `commands` 并行执行多条命令。装了 RTK 时输出会被压缩，传 `raw: true` 可以跳过压缩。 |
| `grep` | 用 ripgrep 搜索，选项和内置 Grep 相同。`queries` 可以在一次调用里做多次搜索。 |
| `glob` | 按内置 Glob 的规则找文件，最新的排在前面。`queries` 可以一次传多个模式。 |
| `outline` | 列出 ts、js、py、java、c、cpp、cs、go、rs、md、css、sh 和 ps1 文件里的符号和行号，方便只读需要的那一段。 |
| `tree` | 给出一个紧凑的项目概览，会遵守 `.gitignore`。 |

`run.commands` 里的一项也可以直接启动 Windows 程序：`{"argv":["git","status","--short"],"cwd":"C:/path/to/repo"}`。每个参数都原样传入，超时时会结束整棵进程树。脚本和管道仍然用原来的 `command` 和 `shell` 字段。

`run`、`grep` 和 `glob` 标记为始终加载，Claude 调用它们之前不用先走一趟 ToolSearch。

## 安装选项

| 开关 | 作用 |
|---|---|
| `-InstallDeps` | 用 winget 安装缺少的工具：Bun、Rustup、Git、ripgrep、PowerShell 7 和 RTK。 |
| `-InstallDir <path>` | FastTerm 的安装位置，默认是 `%USERPROFILE%\.local\fastterm`。 |
| `-Codex` | 同时配置 Codex：在 `~/.codex/config.toml` 里注册服务器，往 `AGENTS.md` 里加一段说明，`-Fastboot` 也会一并应用到 Codex。 |
| `-Fastboot windows,autocad` | 给指定的 MCP 服务套上 fastboot，并预热它们的缓存。 |
| `-NoClaudeMd`、`-NoAgentsMd`、`-NoSettings` | 跳过 CLAUDE.md 说明、AGENTS.md 说明或设置项的修改。 |
| `-Force` | 覆盖已有的安装重新安装。 |

### 安装器会改哪些文件

每个文件在改动之前都会先备份成 `*.fastterm-bak-<time>`，原来的值记录在 `install-state.json` 里。

| 文件 | 改动 |
|---|---|
| `~/.claude.json` | 注册用户级 MCP 服务器 `fastterm`，指向编译好的 Rust 程序。 |
| `~/.claude/settings.json` → `env` | 设置 `MCP_SERVER_CONNECTION_BATCH_SIZE=16` 和 `USE_BUILTIN_RIPGREP=0`。 |
| `~/.claude/CLAUDE.md` | 加一段带标记的说明，让 Claude 优先用 FastTerm（`templates/CLAUDE.md.snippet`）。 |
| RTK 的 `config.toml` | 让 RTK 不改写 `grep`，因为 `rtk grep` 会弄坏 `a{1,3}` 这类带花括号的正则。 |
| 加 `-Codex` 时 | 在 `~/.codex/config.toml` 里加上 `[mcp_servers.fastterm]`，并往 `~/.codex/AGENTS.md` 里加一段说明。 |
| 加 `-Fastboot` 时 | 给指定的服务套上 fastboot，见 [`fastboot/README.md`](fastboot/README.md)。 |

## 卸载

```powershell
powershell -ExecutionPolicy Bypass -File .\uninstall.ps1 -RemoveFiles
```

卸载会把安装器改过的每一项都恢复原样，`setup/sandbox_test.ps1` 会逐字节核对这一点。

<details>
<summary><b>文件</b></summary>
<br>

| 路径 | 用途 |
|---|---|
| `install.ps1`、`uninstall.ps1` | 安装和卸载脚本，支持 Windows PowerShell 5.1 和 PowerShell 7。 |
| `setup/configure.ts` | 安装器背后的配置修改：`install`、`uninstall`、`status`。 |
| `setup/sandbox_test.ps1` | 把给定的配置文件复制一份，装进去、检查、卸载，再核对是否恢复原样。 |
| `templates/` | 安装器写入的 CLAUDE.md、AGENTS.md 说明和设置项。 |
| `term/src/` | Rust 写的 MCP 服务器。`TERM_GIT_ROOT`、`TERM_BASH`、`TERM_PWSH`、`TERM_RTK` 和 `TERM_BASH_SOCKET` 可以覆盖默认设置。 |
| `term/bench_claude.py` | 在真实的 Claude Code 会话里给内置工具和 FastTerm 计时。 |
| `term/verify.py` | 兼容性测试，以及和 Bun 原型对比的 stdio 基准测试。 |
| `term/stress.py` | 大项目压测。 |
| `term/server.ts` 和较早的测试脚本 | Bun 原型和它的辅助脚本。 |
| `fastboot/fastboot.ts`、`fastboot/fbctl.ts` | 代理本身和它的命令行工具（`list`、`wrap`、`unwrap`、`warm`）。 |
| `assets/` | README 封面和它的 HTML 源文件。 |

</details>

## 注意事项

- 每个 Claude Code 或 Codex 会话都会启动自己的 FastTerm 服务器和 shell，会话结束时它们会一起退出。
- `run.commands` 里的批量命令从主 shell 的当前目录开始执行，但不共享主 shell 的状态。
- 和所有 MCP 服务器一样，FastTerm 不受 Claude Code 按路径设置的权限规则约束，在 Codex 里也运行在沙箱之外。依赖沙箱的操作请继续用内置 shell。

## 许可证

[MIT](LICENSE)

</details>

<details open>
<summary><b>English</b></summary>

<p align="center">
  <b>A warm, always-ready terminal for Claude Code and Codex on Windows.</b><br>
  Shell commands finish in about a millisecond, and slow MCP servers stop holding up the start of a session.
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

</details>
