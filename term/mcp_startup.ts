// Measure MCP server cold start: time to initialize response and tools/list response.
// Usage: bun mcp_startup.ts <label> <command> [args...]   (env: PYTHONPATH etc. inherited)
import { spawn } from "node:child_process";

const [label, cmd, ...args] = process.argv.slice(2);
const t0 = performance.now();
const p = spawn(cmd, args, { stdio: ["pipe", "pipe", "pipe"], env: process.env });
let buf = "";
const marks: Record<string, number> = {};
const send = (o: unknown) => p.stdin.write(JSON.stringify(o) + "\n");
p.stdout.on("data", (d) => {
  buf += d.toString("utf8");
  let i;
  while ((i = buf.indexOf("\n")) >= 0) {
    const line = buf.slice(0, i); buf = buf.slice(i + 1);
    let m: any; try { m = JSON.parse(line); } catch { continue; }
    if (m.id === 1) {
      marks.initialize = performance.now() - t0;
      send({ jsonrpc: "2.0", method: "notifications/initialized" });
      send({ jsonrpc: "2.0", id: 2, method: "tools/list" });
    } else if (m.id === 2) {
      marks.tools = performance.now() - t0;
      console.log(`${label.padEnd(22)} initialize ${(marks.initialize / 1000).toFixed(2)}s  tools/list ${(marks.tools / 1000).toFixed(2)}s  (${m.result?.tools?.length ?? "?"} tools)`);
      p.kill(); process.exit(0);
    }
  }
});
send({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2025-03-26", capabilities: {}, clientInfo: { name: "bench", version: "1" } } });
setTimeout(() => { console.log(`${label}: timeout`, marks); p.kill(); process.exit(1); }, 90000);
