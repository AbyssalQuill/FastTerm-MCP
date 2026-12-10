# FastTerm 命令指南

　　FastTerm 通过 stdio 提供 MCP 服务，Windows 和 Linux 都能用。单条 Bash 或 PowerShell 命令跑在常驻的主 shell 里，工作目录和环境变量会一直保留到下一次调用。`commands` 里的每一项各自用一个独立的 shell，互不影响，同一批里也可以混用不同的执行方式。

## 几种调用方式

<table>
<thead><tr><th align="center">请求</th><th align="center">效果</th></tr></thead>
<tbody>
<tr><td align="left"><code>{"shell":"direct","command":"la","cwd":"."}</code></td><td align="left">不启动 shell，直接在服务器进程里列出目录下的所有条目。</td></tr>
<tr><td align="left"><code>{"shell":"direct","command":"head -20 'file name.txt'"}</code></td><td align="left">在进程内读文件，路径按字面解析。</td></tr>
<tr><td align="left"><code>{"argv":["git","status","--short"],"background":true}</code></td><td align="left">不经过 shell 直接启动程序，立刻返回任务编号。</td></tr>
<tr><td align="left"><code>{"shell":"bash","command":"cargo build","background":true}</code></td><td align="left">在一个单独的 Bash 里跑命令，立刻返回任务编号。</td></tr>
<tr><td align="left"><code>{"job_id":1,"wait_ms":60000}</code></td><td align="left">取任务结果。任务还没跑完时最多等 60,000 ms，跑完就立刻返回输出和退出码。</td></tr>
</tbody>
</table>

## direct 模式

　　direct 模式支持 `ls`、`la`、`ll`、`pwd`、`cat`、`head`、`tail`、`echo`、`wc`、`which`、`true` 和 `false`。参数可以用单引号或双引号括起来，但不做任何 shell 展开，遇到管道、通配符、`$`、`~` 这类写法会直接报错，提示改用 Bash 或 PowerShell。它不会改变主 shell 的工作目录。

　　`ls` 支持 `-a`、`-A`、`-l`、`-1` 和 `-d`，每个条目占一行，长格式依次给出类型、字节数和名字。`la` 等于 `ls -a`，`ll` 等于 `ls -l`。`head` 和 `tail` 接受 `-n N`、`-nN` 和 `-N` 三种写法，`tail -n +N` 从第 N 行开始输出到文件末尾。`echo` 支持 `-n`；`wc` 支持 `-l`、`-w` 和 `-c`；`which` 在进程内按当前 `PATH` 查找可执行文件。读文件的命令只接受普通文件。

　　路径按本机格式解析。在 Windows 上，Git Bash 风格的 `/c/Users/...` 会转换成 `C:/Users/...`。`/tmp`、`/usr/bin` 这类路径只在 Git Bash 里有意义，当成 Windows 路径会指向当前盘符下另一个目录，所以 direct 模式会拒绝它们并提示改用 Bash，而不是悄悄读错地方。

## 后台任务

　　加上 `background: true` 后，服务器在大约 0.1 ms 内回一句 `[job 1 · queued]`，然后才开始真正执行，所以模型不用干等编译或测试跑完。四种执行方式都能放到后台：单条 shell 命令、`argv`、direct 和 `commands` 批量。

　　后台的单条 Bash 或 PowerShell 命令不在主 shell 里跑，而是从备用 shell 池里取一个新的，起点是当前工作目录。这样做有三个结果：

1. **后台任务不堵主 shell。** 一次跑 3 分钟的编译放到后台以后，后面的同步命令照常在主 shell 里执行，不用排队。
2. **后台任务不改主 shell 的状态。** 任务里的 `cd` 和 `export` 只在它自己的 shell 里生效，超时被结束时也只结束这一个 shell，主 shell 的工作目录和变量都还在。反过来，后台任务也看不到你在主 shell 里 `export` 的变量，需要的话写进命令本身。
3. **默认超时是 1 小时。** 同步命令默认 120,000 ms 超时，后台任务没给 `timeout_ms` 时用 3,600,000 ms。

　　取结果时传 `job_id`。只传它会立刻返回，任务没跑完就是 `[job 1 · pending]`；再加上 `wait_ms` 就会等到任务跑完或等待时间用完再回复，最长 100,000 ms。客户端对一次 MCP 工具调用有自己的时限：Codex 默认是 300,000 ms，Claude Code 由 `MCP_TOOL_TIMEOUT` 决定，常见的设置是 120,000 ms，超过就会断开。所以可能跑超过 100,000 ms 的命令应该放到后台，再分几次等结果。任务结果只保存在当前这次服务器进程里，最多留 128 条，满了以后最早完成的会被丢掉。

## 让整个任务更快

　　互不依赖的命令放进同一个 `commands`，可以少几次工具调用，每少一次就省下一个模型步骤。只有在模型还有别的事可做时才值得用后台任务，否则直接同步执行更省事，因为后台任务还要多一次取结果的调用。编译和下载本身要花的时间是省不掉的。

　　想看一次 Claude Code 会话的时间花在哪里，可以在仓库根目录运行 `python term/bench_claude.py --analyze 会话记录.jsonl`。脚本只在本地读这份记录，输出汇总后的耗时。统计区间里可能包含两条用户消息之间的空闲时间；并行的工具调用会先合并区间，不会重复计算。

## 编译和测试

　　运行 `cargo build --locked --release` 编译。在 Windows 上测试用的是 Git Bash 和 PowerShell，在 Linux 上是 Bash 和 PowerShell，可以用 `TERM_BASH` 或 `TERM_PWSH` 指定其他位置。

　　`python verify.py --exe 程序路径` 会检查五个工具、shell 状态、direct 模式和后台任务，再加上 `--benchmark-run 基准程序` 就会测本地 stdio 往返的 p50 和 p95。基准测试会把 direct 读文件的完整耗时和普通命令的回执耗时分开统计。

　　在 Linux 上可以直接编译并注册到 Claude Code，在仓库根目录运行：

```sh
cargo build --locked --release --manifest-path term/Cargo.toml
claude mcp add --scope user --transport stdio fastterm -- "$(pwd)/term/target/release/fastterm-rust"
```

　　在 Windows 上也可以从 Rust 工具链交叉编译 Linux 版本，只要装了 `x86_64-unknown-linux-musl` 这个 target：

```powershell
$env:RUSTFLAGS = "-C linker=rust-lld -C linker-flavor=ld.lld"
cargo build --locked --release --target x86_64-unknown-linux-musl --manifest-path term/Cargo.toml
```

　　仓库里的 PowerShell 安装器和 fastboot 只面向 Windows。
