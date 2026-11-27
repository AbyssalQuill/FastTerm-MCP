// Smoke test and benchmark for the term MCP server (v2).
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
const call = async (name: string, args: any, show = 600) => {
  const t = Date.now();
  const r = await req("tools/call", { name, arguments: args });
  const text: string = r.result.content[0].text;
  console.log(`--- ${name} ${JSON.stringify(args).slice(0, 80)} (${Date.now() - t}ms, isError=${r.result.isError})\n${text.slice(0, show)}${text.length > show ? `\n...[${text.length} chars]` : ""}`);
};
const ALG = process.argv[2] ?? process.cwd(); // any git repo to test against

await req("initialize", { protocolVersion: "2025-03-26" });
console.log("tools:", (await req("tools/list")).result.tools.map((t: any) => t.name));
await new Promise((r) => setTimeout(r, 1500)); // let shells warm up
await call("run", { command: "echo 中文; true" });
await call("run", { command: "git status", cwd: ALG });
await call("run", { command: "git status", raw: true });
await call("run", { command: "pwd" });
await call("run", { commands: ["git log --oneline -3", "ls | head -5", { command: "Get-ChildItem -Name | Select-Object -First 3", shell: "pwsh" }, "sleep 1; echo slept"] });
await call("run", { shell: "pwsh", command: "$y = 2; $y * 21" });
await call("run", { shell: "pwsh", command: "Get-Item C:/nope" });
const local = (rel: string) => new URL(rel, import.meta.url).pathname.replace(/^\/(\w:)/, "$1");
await call("outline", { paths: [local("./server.ts"), local("../README.md")] }, 1500);
await call("tree", { path: ALG, depth: 2 }, 1500);
let t = Date.now();
for (let i = 0; i < 20; i++) await req("tools/call", { name: "run", arguments: { command: "true" } });
console.log(`20 sequential bash calls: avg ${(Date.now() - t) / 20}ms`);
t = Date.now();
for (let i = 0; i < 20; i++) await req("tools/call", { name: "run", arguments: { shell: "pwsh", command: "1" } });
console.log(`20 sequential pwsh calls: avg ${(Date.now() - t) / 20}ms`);
t = Date.now();
await req("tools/call", { name: "run", arguments: { commands: Array(6).fill("sleep 0.5; echo x") } });
console.log(`6 x 0.5s commands in one parallel batch: ${Date.now() - t}ms`);
p.stdin.end();
