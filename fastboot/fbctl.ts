// fbctl: wrap / unwrap MCP servers with fastboot in Claude Code and Codex configs, list them,
// and warm their caches.
//
//   bun fbctl.ts list
//   bun fbctl.ts wrap   <claude|codex|all> <server...>
//   bun fbctl.ts unwrap <claude|codex|all> <server...|--all>
//   bun fbctl.ts warm   [server...]
//
// Config locations follow FASTTERM_HOME (default: the user profile), so tests can use a sandbox.
import { readFileSync, writeFileSync, existsSync, copyFileSync, statSync, mkdirSync } from "node:fs";
import { spawn } from "node:child_process";
import { join, dirname } from "node:path";
import { homedir } from "node:os";

const here = dirname(new URL(import.meta.url).pathname.replace(/^\/(\w:)/, "$1")).replace(/\\/g, "/");
const ROOT = dirname(here);
export const FB = `${here}/fastboot.ts`;
export const NATIVE_BIN = `${ROOT}/term/bin/fastterm.exe`;
export const CACHE = `${here}/cache`;
const BUN = process.execPath.replace(/\\/g, "/");
const HOME = process.env.FASTTERM_HOME ?? process.env.USERPROFILE ?? homedir();
export const CLAUDE_JSON = join(HOME, ".claude.json");
export const CODEX_TOML = join(HOME, ".codex", "config.toml");
type Client = "claude" | "codex";
type Server = { command?: string; args?: string[]; env?: Record<string, string>; url?: string; type?: string };

const isWrapped = (s: Server) => {
  const first = (s.args?.[0] ?? "").replace(/\\/g, "/");
  return first === "--fastboot" || first.endsWith("/fastboot.ts");
};
const stamp = () => new Date().toISOString().replace(/[:.]/g, "-");
function backup(f: string) { if (existsSync(f)) copyFileSync(f, `${f}.fbctl-bak-${stamp()}`); }

// ---------------------------------------------------------------- Claude (~/.claude.json)
function claudeServers(): Record<string, Server> {
  if (!existsSync(CLAUDE_JSON)) return {};
  return JSON.parse(readFileSync(CLAUDE_JSON, "utf8")).mcpServers ?? {};
}
function editClaude(name: string, fn: (s: Server) => string) {
  if (!existsSync(CLAUDE_JSON)) return `claude: ${CLAUDE_JSON} not found`;
  const d = JSON.parse(readFileSync(CLAUDE_JSON, "utf8"));
  const s: Server | undefined = d.mcpServers?.[name];
  if (!s) return `claude: no server named ${name}`;
  const before = JSON.stringify(s);
  const msg = fn(s);
  if (JSON.stringify(s) !== before) { backup(CLAUDE_JSON); writeFileSync(CLAUDE_JSON, JSON.stringify(d, null, 2)); }
  return `claude: ${msg}`;
}

// ---------------------------------------------------------------- Codex (~/.codex/config.toml)
// Edited as text so comments and layout survive; every write is re-parsed to validate it.
function codexServers(): Record<string, Server> {
  if (!existsSync(CODEX_TOML)) return {};
  return (Bun.TOML.parse(readFileSync(CODEX_TOML, "utf8")) as any).mcp_servers ?? {};
}
const q = (v: string) => JSON.stringify(v); // TOML basic strings accept JSON escapes
function editCodex(name: string, next: (s: Server) => { command: string; args: string[] } | string) {
  if (!existsSync(CODEX_TOML)) return `codex: ${CODEX_TOML} not found`;
  const text = readFileSync(CODEX_TOML, "utf8");
  const s = codexServers()[name];
  if (!s) return `codex: no server named ${name}`;
  const r = next(s);
  if (typeof r === "string") return `codex: ${r}`;
  const head = new RegExp(`^\\[mcp_servers\\.(?:"${name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}"|${name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")})\\]\\s*$`, "m");
  const m = head.exec(text);
  if (!m) return `codex: section for ${name} not found`;
  const start = m.index + m[0].length;
  const nextSec = text.slice(start).search(/^\[/m);
  const end = nextSec < 0 ? text.length : start + nextSec;
  let body = text.slice(start, end);
  // [ \t] instead of \s: \s would also swallow the newlines that separate this table from the next.
  const cmdLine = /^command[ \t]*=.*$/m, argsLine = /^args[ \t]*=[ \t]*\[.*\][ \t]*$/m;
  if (!cmdLine.test(body)) return `codex: ${name} has no single-line command`;
  if (/^args[ \t]*=[ \t]*\[[^\]\n]*$/m.test(body)) return `codex: ${name} has a multi-line args array; edit it by hand`;
  body = body.replace(cmdLine, `command = ${q(r.command)}`);
  const argsText = `args = [${r.args.map(q).join(", ")}]`;
  body = argsLine.test(body) ? body.replace(argsLine, argsText) : body.replace(cmdLine, (l) => `${l}\n${argsText}`);
  const out = text.slice(0, start) + body + text.slice(end);
  const check = (Bun.TOML.parse(out) as any).mcp_servers?.[name];
  if (check?.command !== r.command || JSON.stringify(check?.args ?? []) !== JSON.stringify(r.args)) return `codex: validation failed for ${name}, nothing written`;
  backup(CODEX_TOML);
  writeFileSync(CODEX_TOML, out);
  return `codex: ok`;
}

// ---------------------------------------------------------------- wrap / unwrap
const wrapped = (client: Client, name: string, s: Server) =>
  existsSync(NATIVE_BIN)
    ? { command: NATIVE_BIN, args: ["--fastboot", "--name", `${client}-${name}`, "--cache-dir", CACHE, "--", s.command!, ...(s.args ?? [])] }
    : { command: BUN, args: [FB, "--name", `${client}-${name}`, "--", s.command!, ...(s.args ?? [])] };
const unwrapped = (s: Server) => { const a = s.args ?? []; const i = a.indexOf("--"); return { command: a[i + 1], args: a.slice(i + 2) }; };

export function wrap(client: Client, name: string): string {
  if (client === "claude") return editClaude(name, (s) => {
    if (s.url || !s.command) return `${name} is not a stdio server, skipped`;
    if (isWrapped(s)) return `${name} already wrapped`;
    Object.assign(s, wrapped("claude", name, s)); return `${name} wrapped`;
  });
  return editCodex(name, (s) => (s.url || !s.command ? `${name} is not a stdio server, skipped` : isWrapped(s) ? `${name} already wrapped` : wrapped("codex", name, s)));
}

export function unwrap(client: Client, name: string): string {
  if (client === "claude") return editClaude(name, (s) => {
    if (!isWrapped(s)) return `${name} is not wrapped`;
    Object.assign(s, unwrapped(s)); if (!s.args?.length) delete s.args; return `${name} unwrapped`;
  });
  return editCodex(name, (s) => (isWrapped(s) ? unwrapped(s) : `${name} is not wrapped`));
}

export function list() {
  const rows: { client: Client; name: string; wrapped: boolean; kind: string }[] = [];
  for (const [client, servers] of [["claude", claudeServers()], ["codex", codexServers()]] as const)
    for (const [name, s] of Object.entries(servers)) rows.push({ client, name, wrapped: isWrapped(s), kind: s.url ? "http" : "stdio" });
  return rows;
}

// ---------------------------------------------------------------- warm
export async function warm(only: string[] = []): Promise<string[]> {
  mkdirSync(CACHE, { recursive: true });
  const targets: { id: string; s: Server }[] = [];
  for (const [client, servers] of [["claude", claudeServers()], ["codex", codexServers()]] as const)
    for (const [name, s] of Object.entries(servers))
      if (isWrapped(s) && (!only.length || only.includes(name))) targets.push({ id: s.args![s.args!.indexOf("--name") + 1], s });
  return Promise.all(targets.map(({ id, s }) => new Promise<string>((resolve) => {
    const file = join(CACHE, `${id}.json`);
    const before = existsSync(file) ? statSync(file).mtimeMs : 0;
    const t0 = Date.now();
    const p = spawn(s.command!, s.args ?? [], { stdio: ["pipe", "ignore", "ignore"], env: { ...process.env, ...(s.env ?? {}) } });
    p.on("error", () => {});
    p.stdin!.write(JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2025-03-26", capabilities: {}, clientInfo: { name: "fbctl", version: "1" } } }) + "\n");
    const done = (ok: boolean) => { clearInterval(iv); try { p.stdin!.end(); } catch {} setTimeout(() => p.kill(), 800); resolve(`${id.padEnd(18)} ${ok ? "cached" : "FAILED"} in ${((Date.now() - t0) / 1000).toFixed(1)}s`); };
    const iv = setInterval(() => {
      if (existsSync(file) && statSync(file).mtimeMs > before) done(true);
      else if (Date.now() - t0 > 120000) done(false);
    }, 300);
  })));
}

// ---------------------------------------------------------------- CLI
if (import.meta.main) {
  const [cmd, a1, ...rest] = process.argv.slice(2);
  const clients = (c: string): Client[] => (c === "all" ? ["claude", "codex"] : c === "claude" || c === "codex" ? [c] : []);
  if (cmd === "list") {
    const rows = list();
    if (!rows.length) console.log("no MCP servers found");
    for (const r of rows) console.log(`${r.client.padEnd(7)} ${r.name.padEnd(16)} ${r.kind.padEnd(6)} ${r.wrapped ? "fastboot" : ""}`);
  } else if ((cmd === "wrap" || cmd === "unwrap") && clients(a1).length && rest.length) {
    for (const c of clients(a1)) {
      const names = rest[0] === "--all" ? list().filter((r) => r.client === c && r.wrapped).map((r) => r.name) : rest;
      for (const n of names) console.log((cmd === "wrap" ? wrap : unwrap)(c, n));
    }
    if (cmd === "wrap") console.log("next: bun fbctl.ts warm   (builds caches so the first start is instant)");
  } else if (cmd === "warm") {
    const out = await warm([a1, ...rest].filter(Boolean));
    console.log(out.length ? out.sort().join("\n") : "no fastboot-wrapped servers");
    if (out.some((l) => l.includes("FAILED"))) process.exitCode = 1;
  } else {
    console.log("usage: bun fbctl.ts list | wrap <claude|codex|all> <server...> | unwrap <claude|codex|all> <server...|--all> | warm [server...]");
    process.exitCode = 2;
  }
}
