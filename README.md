<p align="center">
  <a href="https://github.com/AbyssalQuill/FastTerm-MCP/releases/tag/promo-video"><img src="assets/cover.png" width="100%" alt="FastTerm MCP：给 Windows 上的 Claude Code 和 Codex 准备的常驻终端。点击观看 3 分钟宣传视频"></a>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/license-MIT-F5B800?style=flat-square" alt="MIT License">
  <img src="https://img.shields.io/badge/platform-Windows-15161A?style=flat-square" alt="Windows">
  <img src="https://img.shields.io/badge/server-Rust-15161A?style=flat-square" alt="Rust server">
  <img src="https://img.shields.io/badge/works%20with-Claude%20Code-D97757?style=flat-square" alt="Claude Code">
  <img src="https://img.shields.io/badge/works%20with-Codex-15161A?style=flat-square" alt="Codex">
  <a href="https://m8ven.ai/mcp/abyssalquill-fastterm-mcp-vqwmky?s=readme"><img src="https://m8ven.ai/badge/mcp/abyssalquill-fastterm-mcp-vqwmky?v=bcb5b75087acc726ab09ea3e894205b1" alt="M8ven Score"></a>
</p>

<p align="center">
  <b>给 Windows 上的 Claude Code 和 Codex 准备的常驻终端。</b><br>
  shell 命令在常驻进程里一毫秒左右就能跑完，启动慢的 MCP 服务也不会再拖住会话开头。
</p>

<p align="center">
  <a href="#宣传视频">宣传视频</a> &middot;
  <a href="#实测结果">实测结果</a> &middot;
  <a href="#技术原理">技术原理</a> &middot;
  <a href="#快速开始">快速开始</a> &middot;
  <a href="#工具">工具</a> &middot;
  <a href="#安装选项">安装选项</a> &middot;
  <a href="#卸载">卸载</a>
</p>

<a name="宣传视频"></a>

https://github.com/user-attachments/assets/11a5c822-b597-44ea-ac1a-8edb2e0c7e0a

<p align="center"><sub>3 分钟宣传视频，有声音。1080p60 高清版在 <a href="https://github.com/AbyssalQuill/FastTerm-MCP/releases/tag/promo-video">Release</a> 里下载。</sub></p>

---

　　在 Windows 上，Claude Code 每执行一条 shell 命令都要新开一个 Git Bash 或 PowerShell 进程，用完就扔掉。Bash 每次大约要 260 ms，PowerShell 要 1,380 ms 左右，而且每次调用都得重来一遍。

　　FastTerm 是一个 MCP 服务器，它在整个会话期间把这两个 shell 一直开着，你的命令直接交给它们执行，搜索也是同样的思路。它还附带一个叫 fastboot 的小代理，专门对付那些启动很慢的 MCP 服务，免得它们拖住会话开头。

　　内置工具一个都没有去掉，需要的时候照样可以用。

## 实测结果

　　下面的数据都来自同一台 Windows 11 电脑（12 个逻辑处理器），2026 年 11 月 27 日用 Claude Code 2.1.330 测得，表里的数字都是中位数。

　　**最初状态**是这个项目开始前的样子，也就是什么都没配置的内置 Bash、PowerShell、Grep 和 Glob。这组数据只测一次，之后一直作为固定基准，以后每个版本都拿它来比。**现在**是 FastTerm 1.0.0 加上 fastboot 和安装器写入的设置。

<table>
<thead><tr><th align="center">一览</th><th align="center">最初状态</th><th align="center">现在</th><th align="center">倍数</th><th align="center">提速</th></tr></thead>
<tbody>
<tr><td align="left">PowerShell 每条命令（shell 层）</td><td align="right">1,378 ms</td><td align="right"><b>1.29 ms</b></td><td align="right">1,068×</td><td align="right">+106,722%</td></tr>
<tr><td align="left">Claude 里调用一次 PowerShell</td><td align="right">1,400 ms</td><td align="right"><b>22 ms</b></td><td align="right">64×</td><td align="right">+6,264%</td></tr>
<tr><td align="left">三次 Glob 合成一次批量调用</td><td align="right">2,020 ms</td><td align="right"><b>24 ms</b></td><td align="right">84×</td><td align="right">+8,317%</td></tr>
<tr><td align="left">12 个 MCP 服务全部连上</td><td align="right">28,600 ms</td><td align="right"><b>3,334 ms</b></td><td align="right">8.6×</td><td align="right">+758%</td></tr>
</tbody>
</table>

### 怎么算的

　　耗时越短速度越快，两者成反比，所以提速按下面的式子计算：

<p align="center"><i>S</i> = (<i>T</i><sub>0</sub> / <i>T</i><sub>1</sub> − 1) × 100%</p>

　　其中 <i>T</i><sub>0</sub> 是最初状态的耗时，现在的耗时记作 <i>T</i><sub>1</sub>。

　　拿上表 PowerShell 那一行来说，shell 执行一条命令原来要 1,378 ms，现在只要 1.29 ms，代入得 <i>S</i> = (1378 / 1.29 − 1) × 100% = 106,722%，也就是说速度是原来的 1,068 倍。

　　命令输出大小这类“量”的指标不看速度，而是看省下了多少：

<p align="center"><i>R</i> = (<i>N</i><sub>0</sub> − <i>N</i><sub>1</sub>) / <i>N</i><sub>0</sub> × 100%</p>

　　在 Claude Code 里，一次工具调用并不只是执行命令本身。Claude Code 会先判断这次调用是否允许，然后才去执行：

<p align="center"><i>T</i> = <i>T</i><sub>p</sub> + <i>T</i><sub>e</sub></p>

　　其中 <i>T</i><sub>p</sub> 是权限判定的耗时，执行的耗时记作 <i>T</i><sub>e</sub>。调试日志里这两部分的中位数如下：

<table>
<thead><tr><th align="center">工具</th><th align="center">权限判定</th><th align="center">执行</th></tr></thead>
<tbody>
<tr><td align="left">内置 Grep</td><td align="right">190 ms</td><td align="right">184 ms</td></tr>
<tr><td align="left">内置 Glob</td><td align="right">181 ms</td><td align="right">261 ms</td></tr>
<tr><td align="left">内置 Bash</td><td align="right">6.5 ms</td><td align="right">239 ms</td></tr>
<tr><td align="left">FastTerm Bash</td><td align="right"><b>2 ms</b></td><td align="right"><b>0.72 ms</b></td></tr>
<tr><td align="left">FastTerm PowerShell</td><td align="right"><b>2 ms</b></td><td align="right"><b>1.29 ms</b></td></tr>
<tr><td align="left">FastTerm Grep</td><td align="right"><b>1.5 ms</b></td><td align="right"><b>25 ms</b></td></tr>
</tbody>
</table>

　　内置的搜索工具光是权限判定就要 190 ms 左右，这时 ripgrep 还没开始干活。MCP 工具走的检查要轻得多，所以 FastTerm 两头都占了便宜：命令本身跑得更快，围绕它的那些开销也基本没有了。

### Claude 里每次调用

　　从发起工具调用到拿到结果的时间，取自会话记录。最初状态用的是内置的 Bash 或 PowerShell 工具，现在用的是 FastTerm 的 `run`。

<table>
<thead><tr><th align="center">项目</th><th align="center">最初状态</th><th align="center">现在</th><th align="center">倍数</th><th align="center">提速</th></tr></thead>
<tbody>
<tr><td align="left">Bash 单条命令</td><td align="right">270 ms</td><td align="right"><b>22 ms</b></td><td align="right">12×</td><td align="right">+1,127%</td></tr>
<tr><td align="left">会话里第一条 Bash</td><td align="right">1,740 ms</td><td align="right"><b>73 ms</b></td><td align="right">24×</td><td align="right">+2,284%</td></tr>
<tr><td align="left">PowerShell 单条命令</td><td align="right">1,400 ms</td><td align="right"><b>22 ms</b></td><td align="right">64×</td><td align="right">+6,264%</td></tr>
<tr><td align="left">会话里第一条 PowerShell</td><td align="right">2,850 ms</td><td align="right"><b>30 ms</b></td><td align="right">95×</td><td align="right">+9,400%</td></tr>
<tr><td align="left">5 条 Bash 命令合成一次批量调用</td><td align="right">2,800 ms</td><td align="right"><b>219 ms</b></td><td align="right">13×</td><td align="right">+1,179%</td></tr>
</tbody>
</table>

　　会话里的第一条命令以前是最慢的，因为内置 Bash 工具得先给你的 shell 配置拍一份快照才能开工。FastTerm 在启动 2,500 ms 后就把 shell 准备好了，等模型想好第一条命令时，它们早就在那儿等着了。

### shell 层

　　只算 shell 自己执行命令花的时间，不包括 Claude Code 在外面做的那些事。

<table>
<thead><tr><th align="center">项目</th><th align="center">最初状态</th><th align="center">现在</th><th align="center">倍数</th><th align="center">提速</th></tr></thead>
<tbody>
<tr><td align="left">Bash 每条命令</td><td align="right">262 ms</td><td align="right"><b>0.72 ms</b></td><td align="right">364×</td><td align="right">+36,289%</td></tr>
<tr><td align="left">PowerShell 每条命令</td><td align="right">1,378 ms</td><td align="right"><b>1.29 ms</b></td><td align="right">1,068×</td><td align="right">+106,722%</td></tr>
</tbody>
</table>

### 搜索文件

　　FastTerm 的 `grep` 和 `glob` 用的是同一个 ripgrep 引擎，参数也和内置工具一致。

<table>
<thead><tr><th align="center">项目</th><th align="center">最初状态</th><th align="center">现在</th><th align="center">倍数</th><th align="center">提速</th></tr></thead>
<tbody>
<tr><td align="left">Grep 单次</td><td align="right">440 ms</td><td align="right"><b>37 ms</b></td><td align="right">12×</td><td align="right">+1,089%</td></tr>
<tr><td align="left">3 次 Grep 合成一次批量调用</td><td align="right">1,430 ms</td><td align="right"><b>35 ms</b></td><td align="right">41×</td><td align="right">+3,986%</td></tr>
<tr><td align="left">Glob 单次</td><td align="right">650 ms</td><td align="right"><b>26 ms</b></td><td align="right">25×</td><td align="right">+2,400%</td></tr>
<tr><td align="left">3 次 Glob 合成一次批量调用</td><td align="right">2,020 ms</td><td align="right"><b>24 ms</b></td><td align="right">84×</td><td align="right">+8,317%</td></tr>
</tbody>
</table>

### MCP 启动

　　从会话开始算起，到每个服务报告连接成功为止。

<table>
<thead><tr><th align="center">项目</th><th align="center">最初状态</th><th align="center">现在</th><th align="center">倍数</th><th align="center">提速</th></tr></thead>
<tbody>
<tr><td align="left">12 个服务全部连上</td><td align="right">28,600 ms</td><td align="right"><b>3,334 ms</b></td><td align="right">8.6×</td><td align="right">+758%</td></tr>
<tr><td align="left"><code>windows</code>（Python 服务）</td><td align="right">28,600 ms</td><td align="right"><b>1,932 ms</b></td><td align="right">15×</td><td align="right">+1,380%</td></tr>
<tr><td align="left"><code>windows</code> 单独握手</td><td align="right">16,400 ms</td><td align="right"><b>127 ms</b></td><td align="right">129×</td><td align="right">+12,813%</td></tr>
<tr><td align="left"><code>playwright</code></td><td align="right">24,800 ms</td><td align="right"><b>2,133 ms</b></td><td align="right">12×</td><td align="right">+1,063%</td></tr>
<tr><td align="left"><code>autocad</code></td><td align="right">9,700 ms</td><td align="right"><b>1,872 ms</b></td><td align="right">5.2×</td><td align="right">+418%</td></tr>
<tr><td align="left"><code>rea</code></td><td align="right">7,300 ms</td><td align="right"><b>1,871 ms</b></td><td align="right">3.9×</td><td align="right">+290%</td></tr>
<tr><td align="left"><code>vmware</code></td><td align="right">10,700 ms</td><td align="right"><b>3,334 ms</b></td><td align="right">3.2×</td><td align="right">+221%</td></tr>
</tbody>
</table>

### 命令输出

　　装了 [RTK](https://github.com/rtk-ai/rtk) 的话，`run` 会先把啰嗦的命令输出压缩一遍，再交给模型。

<table>
<thead><tr><th align="center">项目</th><th align="center">最初状态</th><th align="center">现在</th><th align="center">节省</th></tr></thead>
<tbody>
<tr><td align="left">命令输出大小（本机累计 94 条命令）</td><td align="right">100%</td><td align="right"><b>56.3%</b></td><td align="right">44%</td></tr>
</tbody>
</table>

### 大项目压测

　　这一组是 FastTerm 1.0.0 自己的绝对数字，测试项目由脚本生成，共 32,832 个文件、250.6 MiB。每一行先预热一轮，再取 4 到 7 轮的中位数和 95 分位数。

<table>
<thead><tr><th align="center">场景</th><th align="center">中位数</th><th align="center">p95</th></tr></thead>
<tbody>
<tr><td align="left">4 条 Grep，32,768 个源码文件</td><td align="right"><b>4,620 ms</b></td><td align="right">4,647 ms</td></tr>
<tr><td align="left">4 个 Glob，同一项目</td><td align="right"><b>246 ms</b></td><td align="right">254 ms</td></tr>
<tr><td align="left">Glob 全部 32,768 个源码文件</td><td align="right"><b>244 ms</b></td><td align="right">252 ms</td></tr>
<tr><td align="left">Glob 限定在一个子目录</td><td align="right"><b>22 ms</b></td><td align="right">25 ms</td></tr>
<tr><td align="left">Grep 122 MiB 文本</td><td align="right"><b>43 ms</b></td><td align="right">45 ms</td></tr>
<tr><td align="left">Tree，32,832 个文件</td><td align="right"><b>89 ms</b></td><td align="right">94 ms</td></tr>
<tr><td align="left">Grep 一个 ComfyUI 仓库</td><td align="right"><b>192 ms</b></td><td align="right">193 ms</td></tr>
<tr><td align="left">Bash 计算 24 个 8 MiB 文件的哈希</td><td align="right"><b>2,408 ms</b></td><td align="right">2,576 ms</td></tr>
<tr><td align="left">一次批量跑 128 个独立 Bash 任务</td><td align="right"><b>5,811 ms</b></td><td align="right">5,871 ms</td></tr>
<tr><td align="left">Bash 捕获并截断 64 MiB 输出</td><td align="right"><b>373 ms</b></td><td align="right">390 ms</td></tr>
<tr><td align="left">一条短 Bash 命令</td><td align="right"><b>0.56 ms</b></td><td align="right">0.65 ms</td></tr>
</tbody>
</table>

<details>
<summary><b>测量方法和复现步骤</b></summary>
<br>

　　Claude 里的调用耗时取自会话记录，从每次工具调用算到它的结果。shell 层的数字里，内置工具取 Claude Code 调试日志里 `tool_dispatch` 的执行耗时，FastTerm 则用它自己报告的耗时，精确到 0.01 ms。MCP 启动取自 `--debug-file` 日志里各服务的连接耗时，`windows` 的单独握手是直接对 fastboot 测的。

　　现在这一列来自三个 Claude Code 会话，由 `claude-haiku-5-5` 驱动，单次调用的每一项在每个会话里重复 5 到 8 次。最初状态那一列是固定基准。

　　同一天又把什么都没改的内置工具测了一遍，Bash、PowerShell、Grep 和 Glob 的单次调用分别是 252 ms, 1,291 ms, 384 ms, 433 ms。其中 Glob 这次比基准快不少，所以上面 Glob 的提速数字偏乐观一些。

　　也有一些东西完全不受影响：内置的 Read 工具本来就快，大约 300 ms；模型自己思考的时间也不会变。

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

<p align="center">
  <img src="assets/architecture.png" width="100%" alt="FastTerm 架构：Claude Code 通过 MCP 调用 fastterm 的常驻 shell、备用 shell 池和 ripgrep 库；启动慢的 MCP 服务由 fastboot 代理用缓存先应答握手">
</p>

### 为什么快

　　FastTerm 比内置工具快，靠的是下面五件事。

1. **shell 只启动一次，之后一直复用。** 内置 Bash 工具每次调用都会启动一个新的 `bash.exe`，再把你的配置快照加载进去。在 Windows 上启动 MSYS2 程序本身就慢，运行库要先搭好共享内存、进程表和路径转换，这一来一回就是 262 ms。PowerShell 还得启动 .NET 运行时并现场编译代码，要 1,378 ms。FastTerm 在一个会话里只启动一次 Bash 和 PowerShell，之后的命令都交给这两个常驻进程，shell 层的耗时降到 0.72 ms 和 1.29 ms。

2. **Bash 通过本机 socket 收命令，空闲之后也能马上响应。** MSYS2 读取原生程序建立的管道时只能轮询：管道空着就睡一会儿再看，空得越久睡得越久。模型想了几秒才发来的命令，要多等 8 到 11 ms 才会被 Bash 发现。socket 的等待走的是真正的 Windows 事件，所以 FastTerm 让 Bash 用自带的 `/dev/tcp` 连回服务器，核对随机令牌后改走这条连接，空闲 2,000 ms 再发命令也只要约 0.8 ms。`/dev/tcp` 用不了时会自动退回管道，设置 `TERM_BASH_SOCKET=0` 也能强制走管道。

3. **shell 提前启动，但先让其他服务连上。** 会话里的第一条命令以前最慢，内置 Bash 要先生成配置快照，要 1,740 ms。FastTerm 会提前把 shell 准备好，第一条 Bash 只要 73 ms。启动的时机试过两种：服务器一启动就跟着启动的话，同一会话里其他 MCP 服务的连接全都晚了约 800 ms，因为大家都在那一刻抢 CPU。现在等 2,500 ms 或第一条命令到来时再启动，并让 PowerShell 先跑一条简单命令，把编译器热起来。

4. **搜索在进程内完成，还绕开了权限判定。** 内置 Grep 每次先花约 190 ms 做权限判定，再启动 ripgrep 进程。FastTerm 直接链接 ripgrep 的库（`grep-searcher`、`ignore`），在服务器进程里用线程池遍历目录；MCP 工具的权限判定只要 1 到 2 ms。根目录相同的几个查询共用一次遍历，以具体目录开头的模式只遍历那个目录，结果和内置工具一样遵守 `.gitignore`。

5. **启动慢的 MCP 服务先用缓存应答。** 不少 MCP 服务是用 Python 或 Node 写的，光导入依赖就要好几秒，Claude Code 在会话开始时会等着它们。fastboot 挡在这类服务前面，用缓存回答 `initialize` 和 `tools/list`，真正的服务在后台启动，就绪后再转发其余请求；工具列表有变化时会发出 `notifications/tools/list_changed`。新版 Claude Code 连接前会先发 `server/discover` 探测，fastboot 会立刻回绝，免得客户端干等后端。

　　单看每一条，提升都有限；叠在一起，才有上面表里几十倍到上千倍的差距。

　　此外，安装器还会设置两项 Claude Code 环境变量：`MCP_SERVER_CONNECTION_BATCH_SIZE=16` 让所有 MCP 服务同时连接，`USE_BUILTIN_RIPGREP=0` 让内置 Grep 改用更快的系统 ripgrep。

<details>
<summary><b>常驻 shell 怎样收发命令</b></summary>
<br>

　　服务器和常驻 Bash 之间的一次往返是这样的：

```text
服务器 → Bash（socket）   标记 NUL  builtin eval -- '你的命令'  NUL
Bash   → 服务器（stdout）  命令输出……
                          __FASTTERM_<进程号>_<序号>_<退出码>_<当前目录>__FT_END
```

　　Bash 在顶层用 `eval` 执行命令，所以 `cd`、变量和函数都会留到下一次调用。服务器读到结尾那行标记，就拿到了退出码和当前目录，也知道这条命令的输出到头了。命令的标准输入接的是 `/dev/null`，读 stdin 的程序会立刻读到结尾，不会把控制通道里的内容当成输入。

　　PowerShell 那边跑着一个常驻脚本 `pwsh_worker.ps1`，命令用 base64 编码后传进去，输出格式和 Bash 一样。批量的 `commands` 不碰这两个主 shell：每条命令从后台自动补充的备用池里领一个新 shell，用完就丢，所以整批可以并行，彼此也不会共享状态。

　　更多 fastboot 的细节见 [`fastboot/README.md`](fastboot/README.md)。

</details>

### 可选：搜索内容缓存

　　在 Windows 上搜大项目时，最贵的一步是打开文件，因为每次打开都要经过 Defender 这类文件系统过滤驱动。在 32,768 个文件的压测项目上交替测量，原生 ripgrep 每次要 3,503 ms，FastTerm 要 1,761 ms。跑 ripgrep 的那几秒里整机 CPU 是满的，时间主要耗在这些过滤驱动上。

　　设置 `TERM_SEARCH_CACHE_MB=256` 后，FastTerm 会把 256 KiB 以下的文件内容留在内存里。遍历目录时本来就能顺带拿到每个文件的大小和修改时间，只有两样都没变，才直接用内存里的内容；另外还有一个目录监听，收到变化通知就把对应文件从缓存里删掉。同一个项目再搜一次时，4 条查询从 1,923 ms 降到 92 ms，ComfyUI 仓库从 80 ms 降到 30 ms。第一次搜索和原来一样快，代价是内存：压测项目要多占大约 140 MB。

　　它默认关闭，是因为有一种情况会搜到旧内容。另一个程序一直开着文件往里写的时候（比如开发服务器写日志），Windows 会延后更新目录项和变化通知，实测晚了 418 到 1,945 ms，这段时间里缓存给出的还是旧内容。要确认文件变没变只能打开它，而这和直接读一遍差不多贵，所以在用户态补不上这个缺口。用编辑器或 Claude 的 Edit 保存文件不受影响：保存完文件就关闭了，下一次搜索就能看到新内容。

## 快速开始

　　需要 Windows、[Rust（含 Cargo 和 Windows 编译环境）](https://rust-lang.org/tools/install/)、[Git for Windows](https://git-scm.com)，以及用来运行安装器和 fastboot 的 [Bun](https://bun.sh)。PowerShell 7、[RTK](https://github.com/rtk-ai/rtk) 和给 Claude Code 内置搜索用的系统 ripgrep 都是可选的。

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 -InstallDeps
```

　　装好后新开一个 Claude Code 会话，MCP 服务器 `fastterm` 会跟着启动，工具名是 `mcp__fastterm__run`、`mcp__fastterm__grep` 这些。加上 `-Codex` 可以把 Codex 也一起配好。

## 工具

<table>
<thead><tr><th align="center">工具</th><th align="center">作用</th></tr></thead>
<tbody>
<tr><td align="left"><code>run</code></td><td align="left">在常驻的主 shell 里执行命令，<code>cd</code> 之类的状态会保留下来；也可以通过 <code>commands</code> 并行执行多条命令，用 <code>shell: "direct"</code> 免 shell 读文件，或用 <code>background: true</code> 放到后台。装了 RTK 时输出会被压缩，传 <code>raw: true</code> 可以跳过压缩。</td></tr>
<tr><td align="left"><code>grep</code></td><td align="left">用 ripgrep 搜索，选项和内置 Grep 相同。<code>queries</code> 可以在一次调用里做多次搜索。</td></tr>
<tr><td align="left"><code>glob</code></td><td align="left">按内置 Glob 的规则找文件，最新的排在前面。<code>queries</code> 可以一次传多个模式。</td></tr>
<tr><td align="left"><code>outline</code></td><td align="left">列出 ts、js、py、java、c、cpp、cs、go、rs、md、css、sh 和 ps1 文件里的符号和行号，方便只读需要的那一段。</td></tr>
<tr><td align="left"><code>tree</code></td><td align="left">给出一个紧凑的项目概览，会遵守 <code>.gitignore</code>。</td></tr>
</tbody>
</table>

　　`run.commands` 里的一项也可以直接启动程序：`{"argv":["git","status","--short"],"cwd":"C:/path/to/repo"}`。每个参数都原样传入，超时时会结束整棵进程树；脚本和管道仍然用原来的 `command` 和 `shell` 字段。

　　`ls`、`cat`、`head` 这类只读命令可以加 `shell: "direct"`，不启动 shell，在服务器进程里直接执行，大约 1 ms 返回。编译和测试可以加 `background: true` 放到后台，它会在一个单独的 shell 里跑，不堵主 shell；之后用 `job_id` 加 `wait_ms` 取结果，一次调用就能等到跑完。这几种用法的细节见 [FastTerm 命令指南](term/README.md)。

　　`run`、`grep` 和 `glob` 标记为始终加载，Claude 调用它们之前不用先走一趟 ToolSearch。

## 安装选项

<table>
<thead><tr><th align="center">开关</th><th align="center">作用</th></tr></thead>
<tbody>
<tr><td align="left"><code>-InstallDeps</code></td><td align="left">用 winget 安装缺少的工具：Bun、Rustup、Git、ripgrep、PowerShell 7 和 RTK。</td></tr>
<tr><td align="left"><code>-InstallDir &lt;path&gt;</code></td><td align="left">FastTerm 的安装位置，默认是 <code>%USERPROFILE%\.local\fastterm</code>。</td></tr>
<tr><td align="left"><code>-Codex</code></td><td align="left">同时配置 Codex：在 <code>~/.codex/config.toml</code> 里注册服务器，往 <code>AGENTS.md</code> 里加一段说明，<code>-Fastboot</code> 也会一并应用到 Codex。</td></tr>
<tr><td align="left"><code>-Fastboot windows,autocad</code></td><td align="left">给指定的 MCP 服务套上 fastboot，并预热它们的缓存。</td></tr>
<tr><td align="left"><code>-NoClaudeMd</code>、<code>-NoAgentsMd</code>、<code>-NoSettings</code></td><td align="left">跳过 CLAUDE.md 说明、AGENTS.md 说明或设置项的修改。</td></tr>
<tr><td align="left"><code>-Force</code></td><td align="left">覆盖已有的安装重新安装。</td></tr>
</tbody>
</table>

### 安装器会改哪些文件

　　每个文件在改动之前都会先备份成 `*.fastterm-bak-<time>`，原来的值记录在 `install-state.json` 里。

<table>
<thead><tr><th align="center">文件</th><th align="center">改动</th></tr></thead>
<tbody>
<tr><td align="left"><code>~/.claude.json</code></td><td align="left">注册用户级 MCP 服务器 <code>fastterm</code>，指向编译好的 Rust 程序。</td></tr>
<tr><td align="left"><code>~/.claude/settings.json</code> → <code>env</code></td><td align="left">设置 <code>MCP_SERVER_CONNECTION_BATCH_SIZE=16</code> 和 <code>USE_BUILTIN_RIPGREP=0</code>。</td></tr>
<tr><td align="left"><code>~/.claude/CLAUDE.md</code></td><td align="left">加一段带标记的说明，让 Claude 优先用 FastTerm（<code>templates/CLAUDE.md.snippet</code>）。</td></tr>
<tr><td align="left">RTK 的 <code>config.toml</code></td><td align="left">让 RTK 不改写 <code>grep</code>，因为 <code>rtk grep</code> 会弄坏 <code>a{1,3}</code> 这类带花括号的正则。</td></tr>
<tr><td align="left">加 <code>-Codex</code> 时</td><td align="left">在 <code>~/.codex/config.toml</code> 里加上 <code>[mcp_servers.fastterm]</code>，并往 <code>~/.codex/AGENTS.md</code> 里加一段说明。</td></tr>
<tr><td align="left">加 <code>-Fastboot</code> 时</td><td align="left">给指定的服务套上 fastboot，见 <a href="fastboot/README.md"><code>fastboot/README.md</code></a>。</td></tr>
</tbody>
</table>

## 卸载

```powershell
powershell -ExecutionPolicy Bypass -File .\uninstall.ps1 -RemoveFiles
```

　　卸载会把安装器改过的每一项都恢复原样，`setup/sandbox_test.ps1` 会逐字节核对这一点。

<details>
<summary><b>文件</b></summary>
<br>

<table>
<thead><tr><th align="center">路径</th><th align="center">用途</th></tr></thead>
<tbody>
<tr><td align="left"><code>install.ps1</code>、<code>uninstall.ps1</code></td><td align="left">安装和卸载脚本，支持 Windows PowerShell 5.1 和 PowerShell 7。</td></tr>
<tr><td align="left"><code>setup/configure.ts</code></td><td align="left">安装器背后的配置修改：<code>install</code>、<code>uninstall</code>、<code>status</code>。</td></tr>
<tr><td align="left"><code>setup/sandbox_test.ps1</code></td><td align="left">把给定的配置文件复制一份，装进去、检查、卸载，再核对是否恢复原样。</td></tr>
<tr><td align="left"><code>templates/</code></td><td align="left">安装器写入的 CLAUDE.md、AGENTS.md 说明和设置项。</td></tr>
<tr><td align="left"><code>term/src/</code></td><td align="left">Rust 写的 MCP 服务器。<code>TERM_GIT_ROOT</code>、<code>TERM_BASH</code>、<code>TERM_PWSH</code>、<code>TERM_RTK</code>、<code>TERM_BASH_SOCKET</code> 和 <code>TERM_SEARCH_CACHE_MB</code> 可以覆盖默认设置。</td></tr>
<tr><td align="left"><code>term/bench_claude.py</code></td><td align="left">在真实的 Claude Code 会话里给内置工具和 FastTerm 计时。</td></tr>
<tr><td align="left"><code>term/verify.py</code></td><td align="left">兼容性测试，以及和 Bun 原型对比的 stdio 基准测试。</td></tr>
<tr><td align="left"><code>term/stress.py</code></td><td align="left">大项目压测。</td></tr>
<tr><td align="left"><code>term/server.ts</code> 和较早的测试脚本</td><td align="left">Bun 原型和它的辅助脚本。</td></tr>
<tr><td align="left"><code>fastboot/fastboot.ts</code>、<code>fastboot/fbctl.ts</code></td><td align="left">代理本身和它的命令行工具（<code>list</code>、<code>wrap</code>、<code>unwrap</code>、<code>warm</code>）。</td></tr>
<tr><td align="left"><code>assets/</code></td><td align="left">README 的封面和架构图，以及它们的 HTML 源文件。</td></tr>
</tbody>
</table>

</details>

## 注意事项

- 每个 Claude Code 或 Codex 会话都会启动自己的 FastTerm 服务器和 shell，会话结束时它们会一起退出。
- `run.commands` 里的批量命令从主 shell 的当前目录开始执行，但不共享主 shell 的状态。
- 和所有 MCP 服务器一样，FastTerm 不受 Claude Code 按路径设置的权限规则约束，在 Codex 里也运行在沙箱之外。依赖沙箱的操作请继续用内置 shell。

## 许可证

　　[MIT](LICENSE)
