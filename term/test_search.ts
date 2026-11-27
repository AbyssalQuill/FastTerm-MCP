// Smoke test for term grep/glob tools, compared with direct rg output counts.
import { spawn } from "node:child_process";

const p = spawn(process.execPath, [new URL("./server.ts", import.meta.url).pathname.replace(/^\/(\w:)/, "$1")], { stdio: ["pipe", "pipe", "inherit"] });
let buf = "", nextId = 0;
const pending = new Map<number, (r: any) => void>();
p.stdout.on("data", (d) => {
  buf += d.toString("utf8");
  let i;
  while ((i = buf.indexOf("\n")) >= 0) { const m = JSON.parse(buf.slice(0, i)); buf = buf.slice(i + 1); pending.get(m.id)?.(m); pending.delete(m.id); }
});
const req = (method: string, params?: any) => new Promise<any>((res) => { const id = ++nextId; pending.set(id, res); p.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n"); });
const call = async (name: string, args: any, show = 500) => {
  const t = Date.now();
  const r = await req("tools/call", { name, arguments: args });
  const text: string = r.result.content[0].text;
  console.log(`--- ${name} ${JSON.stringify(args).slice(0, 90)} (${Date.now() - t}ms)\n${text.slice(0, show)}${text.length > show ? `\n...[${text.length} chars]` : ""}`);
};
// Search root: first CLI arg, else this FastTerm MCP folder.
const ROOT = process.argv[2] ?? new URL("..", import.meta.url).pathname.replace(/^\/(\w:)/, "$1").replace(/\/$/, "");
await req("initialize", { protocolVersion: "2025-03-26" });
console.log("tools:", (await req("tools/list")).result.tools.map((t: any) => t.name).join(", "));
await call("grep", { pattern: "spawn", path: ROOT }, 300);
await call("grep", { pattern: "function", path: ROOT, output_mode: "count" }, 300);
await call("grep", { pattern: "function \\w+\\(", path: ROOT, output_mode: "content", head_limit: 5, glob: "*.{ts,py}" });
await call("grep", { pattern: "a{1,3}zzz_nomatch", path: ROOT });
await call("grep", { path: ROOT, queries: [{ pattern: "Promise" }, { pattern: "const \\w+ =", output_mode: "count" }, { pattern: "todo", "-i": true }] }, 700);
await call("glob", { pattern: "**/*.ts", path: ROOT, limit: 5 });
await call("glob", { pattern: "*.md", path: ROOT });
await call("glob", { path: ROOT, queries: [{ pattern: "term/*.sh" }, { pattern: "**/*.py" }] }, 600);
p.stdin.end();
