# fastboot

Instant-connect proxy for slow-starting stdio MCP servers (Claude Code, Codex, any MCP client).

The client's `initialize` and `tools/list` are answered from a cache of the backend's last real
answers while the real server boots in the background. Every other request waits for the backend
and passes through unchanged. Once the backend is up, its fresh tool list refreshes the cache;
if it changed, the client receives `notifications/tools/list_changed`. The first start has no
cache yet, so it behaves like the plain server (run `warm` to avoid that).

## fbctl

```powershell
bun fbctl.ts list                         # every MCP server in Claude and Codex, and which are wrapped
bun fbctl.ts wrap claude windows autocad  # client: claude | codex | all
bun fbctl.ts warm                         # build caches for all wrapped servers
bun fbctl.ts unwrap all --all             # restore every wrapped server
```

Only stdio servers can be wrapped. Every edit backs up the config first (`*.fbctl-bak-<time>`);
Codex's TOML is edited in place so comments survive, and each write is re-parsed to validate it.

Under the hood a wrapped entry looks like this (cache file `cache/<name>.json`):

```jsonc
"windows": {
  "command": "C:/path/to/bun.exe",
  "args": ["C:/path/to/fastterm/fastboot/fastboot.ts", "--name", "claude-windows", "--",
           "C:/path/to/windows-mcp.exe", "serve"]
}
```

`bun call_test.ts <tool> '<json args>' -- <server command...>` checks a real tool call end to end.

## Measured

A Python MCP server with a ~16 s cold start connected in 0.13 s through fastboot. Tool calls made
before the backend is ready wait for it and then succeed.
