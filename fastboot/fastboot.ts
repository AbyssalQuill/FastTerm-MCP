// fastboot: instant-connect proxy for slow-starting stdio MCP servers.
//
// The client (Claude Code / Codex) gets `initialize` and `tools/list` answered at
// once from a cache of the backend's last real answers, while the real server
// boots in the background. Every other request waits for the backend and is
// forwarded unchanged. After the backend is up, its fresh tool list refreshes the
// cache; if it changed, the client gets notifications/tools/list_changed.
//
// Usage: bun fastboot.ts --name <id> -- <command> [args...]
import { spawn } from "node:child_process";
import { readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { join, dirname } from "node:path";

const argv = process.argv.slice(2);
const sep = argv.indexOf("--");
if (sep < 0 || sep === argv.length - 1) { console.error("usage: fastboot --name <id> -- <command> [args...]"); process.exit(2); }
const opts = argv.slice(0, sep);
const [cmd, ...cmdArgs] = argv.slice(sep + 1);
const name = opts[opts.indexOf("--name") + 1] ?? "server";
const here = dirname(new URL(import.meta.url).pathname.replace(/^\/(\w:)/, "$1"));
const cacheFile = join(here, "cache", `${name}.json`);
mkdirSync(dirname(cacheFile), { recursive: true });

type Cache = { initResult: any; tools: any[]; savedAt: string };
let cache: Cache | null = null;
try { cache = JSON.parse(readFileSync(cacheFile, "utf8")); } catch {}

const log = (...a: unknown[]) => process.stderr.write(`[fastboot:${name}] ${a.join(" ")}\n`);
const toClient = (o: unknown) => process.stdout.write(JSON.stringify(o) + "\n");

// ---- backend
const backend = spawn(cmd, cmdArgs, { stdio: ["pipe", "pipe", "inherit"], env: process.env });
const toBackend = (o: unknown) => backend.stdin.write(JSON.stringify(o) + "\n");
let ready = false;            // backend finished initialize
let clientInit: any = null;   // client's initialize params
let clientInitId: any = null; // set when the client's initialize is waiting on the backend (no cache)
let servedFromCache = false;
let clientInitializedSeen = false;
const queue: any[] = [];      // client messages waiting for the backend
const pending = new Set<any>(); // client request ids forwarded to the backend

function flush() { while (queue.length) forward(queue.shift()); }
function forward(m: any) { if (m.id !== undefined && m.method) pending.add(m.id); toBackend(m); }

let bbuf = "";
backend.stdout.on("data", (d) => {
  bbuf += d.toString("utf8");
  let i;
  while ((i = bbuf.indexOf("\n")) >= 0) {
    const line = bbuf.slice(0, i).trim(); bbuf = bbuf.slice(i + 1);
    if (!line) continue;
    let m: any; try { m = JSON.parse(line); } catch { continue; }
    if (m.id === "fb-init") {
      if (m.error) { log("backend initialize failed:", JSON.stringify(m.error)); if (clientInitId !== null) toClient({ jsonrpc: "2.0", id: clientInitId, error: m.error }); continue; }
      ready = true;
      if (clientInitId !== null) { toClient({ jsonrpc: "2.0", id: clientInitId, result: m.result }); clientInitId = null; }
      toBackend({ jsonrpc: "2.0", method: "notifications/initialized" });
      cache = { initResult: m.result, tools: cache?.tools ?? [], savedAt: cache?.savedAt ?? "" };
      flush();
      toBackend({ jsonrpc: "2.0", id: "fb-tools", method: "tools/list", params: {} });
      continue;
    }
    if (m.id === "fb-tools") {
      if (m.result?.tools) {
        const fresh = m.result.tools;
        const changed = JSON.stringify(fresh) !== JSON.stringify(cache?.tools ?? []);
        cache = { initResult: cache!.initResult, tools: fresh, savedAt: new Date().toISOString() };
        try { writeFileSync(cacheFile, JSON.stringify(cache)); } catch (e) { log("cache write failed", e); }
        if (changed && servedFromCache && clientInitializedSeen) toClient({ jsonrpc: "2.0", method: "notifications/tools/list_changed" });
      }
      continue;
    }
    if (m.id !== undefined && !m.method) pending.delete(m.id);
    toClient(m);
  }
});
backend.on("exit", (code) => {
  log("backend exited with", code);
  for (const id of pending) toClient({ jsonrpc: "2.0", id, error: { code: -32603, message: `${name} backend exited (${code})` } });
  for (const m of queue) if (m.id !== undefined && m.method) toClient({ jsonrpc: "2.0", id: m.id, error: { code: -32603, message: `${name} backend exited (${code})` } });
  process.exit(code ?? 1);
});

// ---- client
function onClient(m: any) {
  if (m.method === "initialize") {
    clientInit = m.params ?? {};
    toBackend({ jsonrpc: "2.0", id: "fb-init", method: "initialize", params: clientInit });
    if (cache?.initResult) { servedFromCache = true; toClient({ jsonrpc: "2.0", id: m.id, result: cache.initResult }); }
    else clientInitId = m.id;
    return;
  }
  // Newer clients probe with server/discover before initialize. Queued, it would stall the connection
  // until the backend boots, and its late answer makes the client drop the connection: decline it now
  // so the client falls back to initialize, which is answered from cache.
  if (m.method === "server/discover" && clientInit === null) {
    return toClient({ jsonrpc: "2.0", id: m.id, error: { code: -32601, message: "Method not found: server/discover" } });
  }
  if (m.method === "notifications/initialized") { clientInitializedSeen = true; return; } // we send our own to the backend
  if (m.method === "ping" && !ready) return toClient({ jsonrpc: "2.0", id: m.id, result: {} });
  if (m.method === "tools/list" && !ready && cache?.tools?.length) { servedFromCache = true; return toClient({ jsonrpc: "2.0", id: m.id, result: { tools: cache.tools } }); }
  if (!ready) { queue.push(m); return; }
  forward(m);
}

let cbuf = "";
process.stdin.on("data", (d) => {
  cbuf += d.toString("utf8");
  let i;
  while ((i = cbuf.indexOf("\n")) >= 0) {
    const line = cbuf.slice(0, i).trim(); cbuf = cbuf.slice(i + 1);
    if (!line) continue;
    try { onClient(JSON.parse(line)); } catch {}
  }
});
const shutdown = () => { try { backend.stdin.end(); } catch {} setTimeout(() => { backend.kill(); process.exit(0); }, 500); };
process.stdin.on("end", shutdown);
process.stdin.on("close", shutdown);
