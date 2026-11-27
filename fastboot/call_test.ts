// Check that tool calls go through fastboot correctly (including while the backend is still booting).
// Usage: bun call_test.ts <tool> <jsonArgs> -- <server command...>
import { spawn } from "node:child_process";

const a = process.argv.slice(2);
const sep = a.indexOf("--");
const [tool, json] = a.slice(0, sep);
const [cmd, ...args] = a.slice(sep + 1);
const t0 = performance.now();
const s = (n: number) => ((n - t0) / 1000).toFixed(2) + "s";
const p = spawn(cmd, args, { stdio: ["pipe", "pipe", "inherit"], env: process.env });
let buf = "";
const send = (o: unknown) => p.stdin.write(JSON.stringify(o) + "\n");
p.stdout.on("data", (d) => {
  buf += d.toString("utf8");
  let i;
  while ((i = buf.indexOf("\n")) >= 0) {
    const m = JSON.parse(buf.slice(0, i)); buf = buf.slice(i + 1);
    if (m.id === 1) { console.log("initialize at", s(performance.now())); send({ jsonrpc: "2.0", method: "notifications/initialized" }); send({ jsonrpc: "2.0", id: 2, method: "tools/list" }); }
    else if (m.id === 2) { console.log("tools/list at", s(performance.now()), m.result.tools.length, "tools"); send({ jsonrpc: "2.0", id: 3, method: "tools/call", params: { name: tool, arguments: JSON.parse(json) } }); }
    else if (m.id === 3) { const t = m.result?.content?.[0]?.text ?? JSON.stringify(m.error); console.log("tools/call at", s(performance.now()), "isError", m.result?.isError, "\n" + String(t).slice(0, 300)); p.stdin.end(); setTimeout(() => process.exit(0), 800); }
    else if (m.method) console.log("notification:", m.method);
  }
});
send({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2025-03-26", capabilities: {}, clientInfo: { name: "test", version: "1" } } });
setTimeout(() => { console.log("timeout"); process.exit(1); }, 90000);
