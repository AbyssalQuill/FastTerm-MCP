# FastTerm MCP

FastTerm serves MCP over stdio on Windows and Linux. Bash and PowerShell retain
their working directory and shell state between single commands. Batch entries
run in isolation; separate entries can use different execution modes.

## Fast command responses

| Request | Behavior |
| --- | --- |
| `{"shell":"direct","command":"la","cwd":"."}` | List all entries in a local directory without starting a shell. |
| `{"shell":"direct","command":"head -n 20 'file name.txt'"}` | Read literal file paths in-process. |
| `{"argv":["git","status","--short"],"background":true}` | Queue an executable directly; return its job ID immediately. |
| `{"shell":"bash","command":"cargo build","background":true}` | Queue a shell command; return its job ID immediately. |
| `{"job_id":1}` | Return the pending status or the finished output and exit status. |

Direct mode supports `ls`, `la`, `ll`, `pwd`, `cat`, `head`, `tail`, `true`, and
`false`. It uses native paths and accepts single- or double-quoted literal
arguments. There is no shell expansion. Listings use one row per entry:
`ls` supports `-a`, `-A`, `-l`, `-1`, and `-d`; long rows contain the entry type,
byte size, and name. `la` is `ls -a`, and `ll` is `ls -l`. `head` and `tail` accept
`-n N`. File-reading commands accept regular files. Direct mode does not
modify the shell's working directory.

Background mode applies to all `run` execution modes, including batches.
Poll using the integer in `[job 1 · queued]`. While a job is running or waiting
for its shell, polling returns `[job 1 · pending]`. Results are local to the
live server session; older completed entries are dropped as the retained
history fills. Acknowledgement time is independent of command completion time.
Persistent shell commands run in submission order within each shell.

Use Bash or PowerShell for shell syntax and environment state, and `argv` for
executables with literal arguments. `raw:true` bypasses Bash's RTK rewriting.

## Speed up a full task

Batch independent commands with `commands` to reduce client tool calls. Use
`background:true` when the agent has independent work to do while a command
runs; otherwise, a synchronous call avoids an extra result lookup. A build or
download still spends its own time compiling or transferring data.

For an existing Claude Code session, run
`python term/bench_claude.py --analyze PATH_TO_TRANSCRIPT.jsonl` from the
repository root. It reads an existing transcript locally and prints aggregate
timings only. The recorded span can include time between user messages. The
tool intervals are merged so parallel calls count only once.

## Build and measure

Run `cargo build --locked --release`. Windows shell verification uses Git Bash
and PowerShell; Linux uses Bash and PowerShell. Set `TERM_BASH` or `TERM_PWSH`
to override shell locations.

Run `python verify.py --exe PATH --benchmark-run BASELINE` to verify behavior
and measure local MCP stdio p50 and p95. The benchmark separates completed
direct reads from acknowledgements for general commands.

On Linux the Rust MCP server can be configured directly. From the repository
root, build and register it in Claude Code:

```sh
cargo build --locked --release --manifest-path term/Cargo.toml
claude mcp add --scope user --transport stdio fastterm -- "$(pwd)/term/target/release/fastterm-rust"
```

The PowerShell installer and fastboot setup in the repository target Windows.
