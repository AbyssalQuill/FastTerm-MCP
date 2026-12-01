// term v2: fast persistent-shell MCP server for Windows (Git Bash + PowerShell 7).
//
// Why: every built-in shell tool call starts a fresh shell (~1s for bash with
// snapshot + hooks, ~1.3s for pwsh). term keeps warm shells alive, so a command
// costs ~10ms (bash) / ~100ms (pwsh), and it can run many commands in parallel
// in ONE tool call, which saves Claude Code's per-call overhead too.
//
// Tools:
//   run     - one command (stateful primary shell) or many in parallel (warm spares)
//   outline - symbols/headings with line numbers for files, so you Read only what you need
//   tree    - compact, .gitignore-aware directory overview with file counts
import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { writeFileSync, mkdirSync, rmSync, readFileSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, extname, basename } from "node:path";

// Tool locations: env override, else found on PATH, else a common default.
const which = (n: string): string | null => { try { return Bun.which(n) ?? null; } catch { return null; } };
function gitRoot(): string {
  const g = which("git")?.replace(/\\/g, "/");
  const m = g?.match(/^(.*?)\/(cmd|bin|(mingw64|ucrt64|clang64)\/bin)\/git(\.exe)?$/i);
  return m ? m[1] : "C:/Program Files/Git";
}
const GIT = (process.env.TERM_GIT_ROOT ?? gitRoot()).replace(/\\/g, "/");
const BASH = process.env.TERM_BASH ?? `${GIT}/usr/bin/bash.exe`;
const PWSH = process.env.TERM_PWSH ?? which("pwsh") ?? which("powershell") ?? "powershell.exe";
const RTK = process.env.TERM_RTK ?? which("rtk"); // optional: output condensing is skipped without it
const RG = process.env.TERM_RG ?? which("rg") ?? "rg";
const MAX_OUT = Number(process.env.TERM_MAX_OUT ?? 30000);
const SPARES = Number(process.env.TERM_SPARES ?? 2);
const TMP = join(tmpdir(), "term-mcp");
mkdirSync(TMP, { recursive: true });

type Shell = "bash" | "pwsh";
type Result = { out: string; code: number | null; timedOut: boolean; ms: number };
type Job = { id: string; done: (out: string, code: number | null) => void };

// ---------------------------------------------------------------- sessions
class Session {
  proc!: ChildProcess;
  buf = "";
  job: Job | null = null;
  queue: Promise<unknown> = Promise.resolve();
  cwd: string | null = null;

  constructor(public kind: Shell) { this.start(); }

  start() {
    const env: Record<string, string | undefined> = { ...process.env, LANG: "C.UTF-8", PYTHONIOENCODING: "utf-8", PYTHONUTF8: "1" };
    if (this.kind === "bash") {
      env.PATH = `${GIT}/usr/bin;${GIT}/mingw64/bin;`.replace(/\//g, "\\") + process.env.PATH;
      this.proc = spawn(BASH, ["--noprofile", "--norc", "-s"], { stdio: ["pipe", "pipe", "pipe"], env });
      this.proc.stdin!.write("exec 2>&1\n");
    } else {
      this.proc = spawn(PWSH, ["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", "-"], { stdio: ["pipe", "pipe", "pipe"], env });
      this.proc.stdin!.write("[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); $OutputEncoding=[Text.UTF8Encoding]::new($false); $ProgressPreference='SilentlyContinue'\n");
    }
    const proc = this.proc;
    this.buf = "";
    const onData = (d: Buffer) => { if (proc !== this.proc) return; this.buf += d.toString("utf8"); this.check(); };
    proc.stdout!.on("data", onData);
    proc.stderr!.on("data", onData);
    proc.on("exit", () => {
      if (proc !== this.proc) return;
      if (this.job) { const j = this.job; this.job = null; j.done(this.buf + "\n[term: shell exited]", null); }
      this.buf = "";
    });
  }

  restart() { const old = this.proc; this.start(); old.kill(); }
  kill() { this.proc.kill(); }

  check() {
    if (!this.job) return;
    const m = this.buf.match(new RegExp(`__TERM_DONE_${this.job.id}_(-?\\d+)?_(.*?)__TERM_END`));
    if (!m) return;
    const out = this.buf.slice(0, m.index).replace(/\r/g, "");
    this.buf = this.buf.slice(m.index! + m[0].length).replace(/^\r?\n/, "");
    if (m[2]) this.cwd = m[2].trim().replace(/^\/([a-zA-Z])(\/|$)/, (_, d, s) => `${d.toUpperCase()}:${s || "/"}`);
    const code = m[1] === undefined ? null : Number(m[1]);
    const j = this.job; this.job = null; j.done(out, code);
  }

  run(cmd: string, cwd: string | undefined, timeoutMs: number): Promise<Result> {
    const task = () => new Promise<Result>((resolve) => {
      if (this.proc.exitCode !== null) this.start();
      const t0 = Date.now();
      const id = Math.random().toString(36).slice(2, 10);
      let line: string, file: string | null = null;
      if (this.kind === "bash") {
        file = join(TMP, `${id}.sh`);
        writeFileSync(file, cmd, "utf8");
        const cd = cwd ? `cd ${JSON.stringify(cwd.replace(/\\/g, "/"))} && ` : "";
        line = `${cd}source ${JSON.stringify(file.replace(/\\/g, "/"))}; printf '\\n__TERM_DONE_${id}_%s_%s__TERM_END\\n' "$?" "$PWD"\n`;
      } else {
        const b64 = Buffer.from(cmd, "utf8").toString("base64");
        const cd = cwd ? `Set-Location -LiteralPath '${cwd.replace(/'/g, "''")}'; ` : "";
        line = `$global:LASTEXITCODE=0; $__e0=$Error.Count; try { ${cd}. ([ScriptBlock]::Create([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('${b64}')))) 2>&1 | Out-String -Stream -Width 300 } catch { $_ | Out-String -Width 300 }; $__c=$global:LASTEXITCODE; if ($__c -eq 0 -and $Error.Count -gt $__e0) { $__c=1 }; "\`n__TERM_DONE_${id}_$($__c)_$($PWD.Path)__TERM_END"\n`;
      }
      const finish = (r: Omit<Result, "ms">) => { if (file) rmSync(file, { force: true }); resolve({ ...r, ms: Date.now() - t0 }); };
      const timer = setTimeout(() => {
        if (!this.job || this.job.id !== id) return;
        const partial = this.buf.replace(/\r/g, "");
        this.job = null;
        this.restart();
        finish({ out: partial, code: null, timedOut: true });
      }, timeoutMs);
      this.job = { id, done: (out, code) => { clearTimeout(timer); finish({ out, code, timedOut: false }); } };
      this.proc.stdin!.write(line);
      this.check();
    });
    const p = this.queue.then(task, task);
    this.queue = p.catch(() => undefined);
    return p;
  }
}

// One stateful primary per shell kind, plus pre-warmed single-use bash spares
// for parallel batches (they start in the primary's cwd and are discarded after).
const primary: Partial<Record<Shell, Session>> = {};
const getPrimary = (k: Shell) => (primary[k] ??= new Session(k));
const spares: Session[] = [];
const refill = () => { while (spares.length < SPARES) spares.push(new Session("bash")); };
getPrimary("bash"); getPrimary("pwsh"); refill();

function takeSpare(kind: Shell): Session {
  if (kind === "pwsh") return new Session("pwsh");
  const s = spares.shift() ?? new Session("bash");
  setTimeout(refill, 0);
  return s;
}

// ---------------------------------------------------------------- RTK
const RTK_WORDS = /(^|[;&|(]\s*|\s)(git|gh|ls|tree|find|rg|diff|npm|npx|pnpm|bun|bunx|yarn|cargo|pytest|mypy|ruff|tsc|eslint|prettier|jest|vitest|playwright|next|docker|kubectl|go|dotnet|curl|wget|wc|pip|prisma|psql|aws)\b/;
const rtkCache = new Map<string, string>();
function rtkRewrite(cmd: string): string {
  if (!RTK || !RTK_WORDS.test(cmd) || cmd.includes("\n")) return cmd;
  if (rtkCache.has(cmd)) return rtkCache.get(cmd)!;
  let out = cmd;
  try {
    const r = spawnSync(RTK, ["rewrite", cmd], { encoding: "utf8", timeout: 3000 });
    // rtk rewrite prints the rewritten command (exit 0 or 3) or nothing (exit 1)
    const s = (r.stdout ?? "").trim();
    if (s && s !== cmd) out = s;
  } catch {}
  if (rtkCache.size > 500) rtkCache.clear();
  rtkCache.set(cmd, out);
  return out;
}

function clip(s: string, max = MAX_OUT) {
  if (s.length <= max) return s;
  const head = s.slice(0, max * 0.4), tail = s.slice(-max * 0.6);
  return `${head}\n[term: ${s.length - head.length - tail.length} chars omitted; filter the command to see them]\n${tail}`;
}
const fmt = (r: Result, rewritten?: string) => {
  const meta = r.timedOut ? `[timed out; shell restarted · ${r.ms}ms]` : `[exit ${r.code ?? "?"} · ${r.ms}ms${rewritten ? " · rtk" : ""}]`;
  const body = r.out.trimEnd();
  return (body ? body + "\n" : "") + meta;
};

// ---------------------------------------------------------------- outline
const OUTLINE: Record<string, RegExp> = {
  ts: /^\s*(export\s+)?(default\s+)?(async\s+)?(function\*?\s+\w+|class\s+\w+|interface\s+\w+|type\s+\w+\s*[=<]|enum\s+\w+|(const|let)\s+\w+\s*(:[^=]+)?=\s*(async\s*)?(\([^)]*\)|\w+)\s*(:[^=]+)?=>|namespace\s+\w+)|^\s*(public|private|protected|static|async|get|set|\s)*\w+\s*\([^)]*\)\s*(:\s*[^{]+)?\{\s*$/,
  py: /^\s*(async\s+def|def|class)\s+\w+/,
  java: /^\s*(public|private|protected|static|final|abstract|synchronized|\s)*(class|interface|enum|record|[\w<>\[\],\s]+)\s+\w+\s*(\([^)]*\))?\s*(throws [\w, ]+)?\s*\{?\s*$/,
  c: /^(?!\s*(if|for|while|switch|return|else)\b)[\w\*\s&:<>,~]+\s+\**[\w:~]+\s*\([^;]*\)\s*(const)?\s*\{?\s*$|^\s*(struct|class|enum|union|namespace)\s+\w+|^#define\s+\w+/,
  go: /^\s*(func|type)\s+/,
  rs: /^\s*(pub(\([^)]*\))?\s+)?(fn|struct|enum|trait|impl|mod|type|const|static)\s+/,
  md: /^#{1,6}\s+/,
  css: /^[^\s@{}][^{}]*\{\s*$|^@media/,
  sh: /^\s*(function\s+\w+|\w+\s*\(\)\s*\{)/,
  ps1: /^\s*(function|filter|class)\s+[\w-]+/i,
};
const EXT: Record<string, string> = {
  ".ts": "ts", ".tsx": "ts", ".js": "ts", ".jsx": "ts", ".mjs": "ts", ".cjs": "ts", ".vue": "ts", ".py": "py",
  ".java": "java", ".kt": "java", ".cs": "java", ".c": "c", ".h": "c", ".cpp": "c", ".cc": "c", ".hpp": "c",
  ".go": "go", ".rs": "rs", ".md": "md", ".mdx": "md", ".css": "css", ".scss": "css", ".sh": "sh", ".ps1": "ps1", ".psm1": "ps1",
};
function outlineFile(path: string, maxSymbols: number): string {
  let text: string;
  try { if (statSync(path).size > 5_000_000) return `${path}: too large`; text = readFileSync(path, "utf8"); }
  catch (e: any) { return `${path}: ${e.code ?? e.message}`; }
  const lines = text.split(/\r?\n/);
  const lang = EXT[extname(path).toLowerCase()];
  const head = `${path} (${lines.length} lines)`;
  if (!lang) return `${head}\n  [no outline rules for ${extname(path) || "this file"}; Read it with offset/limit]`;
  const re = OUTLINE[lang];
  const hits: string[] = [];
  let inFence = false;
  for (let i = 0; i < lines.length && hits.length < maxSymbols; i++) {
    const l = lines[i];
    if (lang === "md" && /^\s*(```|~~~)/.test(l)) { inFence = !inFence; continue; }
    if (inFence || !l.trim() || l.length > 400) continue;
    if (lang !== "md" && lang !== "css") {
      const indent = l.length - l.trimStart().length;
      if (indent > 4 || /^\s*(if|else|for|while|switch|catch|return|do|try|with|elif|except)\b/.test(l)) continue;
    }
    if (re.test(l)) hits.push(`  ${String(i + 1).padStart(5)}: ${l.trimEnd().slice(0, 140)}`);
  }
  const more = hits.length >= maxSymbols ? `\n  [stopped at ${maxSymbols} symbols]` : "";
  return `${head}\n${hits.join("\n") || "  [no symbols found]"}${more}`;
}

// ---------------------------------------------------------------- tree
function tree(root: string, depth: number, maxLines: number): string {
  const r = spawnSync(RG, ["--files", "--hidden", "--no-require-git", "-g", "!.git", "-g", "!node_modules", root], { encoding: "utf8", maxBuffer: 256 * 1024 * 1024, timeout: 60000 });
  if (r.error) return `tree failed: ${r.error.message}`;
  const base = root.replace(/\\/g, "/").replace(/\/$/, "");
  const files = (r.stdout ?? "").split(/\r?\n/).filter(Boolean).map((f) => f.replace(/\\/g, "/").slice(base.length + 1));
  type Node = { files: string[]; dirs: Map<string, Node>; count: number };
  const mk = (): Node => ({ files: [], dirs: new Map(), count: 0 });
  const top = mk();
  for (const f of files) {
    const parts = f.split("/"); let n = top; n.count++;
    for (let i = 0; i < parts.length - 1; i++) { if (!n.dirs.has(parts[i])) n.dirs.set(parts[i], mk()); n = n.dirs.get(parts[i])!; n.count++; }
    n.files.push(parts[parts.length - 1]);
  }
  const out: string[] = [`${base}/ (${top.count} files, .gitignore-aware, node_modules/.git skipped)`];
  const walk = (n: Node, d: number, ind: string) => {
    for (const [name, c] of [...n.dirs].sort((a, b) => b[1].count - a[1].count)) {
      if (out.length >= maxLines) return;
      out.push(`${ind}${name}/ (${c.count})`);
      if (d < depth) walk(c, d + 1, ind + "  ");
    }
    if (out.length >= maxLines) return;
    const fs = n.files.sort();
    if (fs.length <= 12) for (const f of fs) out.push(`${ind}${f}`);
    else {
      const byExt = new Map<string, number>();
      for (const f of fs) { const e = extname(f) || basename(f); byExt.set(e, (byExt.get(e) ?? 0) + 1); }
      out.push(`${ind}[${fs.length} files: ${[...byExt].sort((a, b) => b[1] - a[1]).map(([e, c]) => `${c} ${e}`).join(", ")}]`);
    }
  };
  walk(top, 1, "  ");
  if (out.length >= maxLines) out.push(`  [stopped at ${maxLines} lines; raise max_lines or narrow path]`);
  return out.join("\n");
}

// ---------------------------------------------------------------- grep / glob
// Same ripgrep engine as the built-in tools, but called from this warm process,
// which skips Claude Code's per-call permission/dispatch overhead (~0.5-1s), and
// several queries can run in parallel in one call.
function rg(args: string[], cwd?: string, timeout = 60000): Promise<{ out: string; code: number | null }> {
  return new Promise((resolve) => {
    const p = spawn(RG, args, { cwd, stdio: ["ignore", "pipe", "pipe"] });
    let out = "", err = "";
    p.stdout.on("data", (d) => (out += d));
    p.stderr.on("data", (d) => (err += d));
    const t = setTimeout(() => p.kill(), timeout);
    p.on("close", (code) => { clearTimeout(t); resolve({ out: out || err, code }); });
    p.on("error", (e) => { clearTimeout(t); resolve({ out: String(e), code: 2 }); });
  });
}
const defaultRoot = () => getPrimary("bash").cwd ?? process.cwd();
// rg matches globs containing '/' relative to its cwd, so run it inside the root and
// prefix results with the root afterwards (paths always use forward slashes).
function target(path: string | undefined) {
  const p = (path ?? defaultRoot()).replace(/\\/g, "/").replace(/\/$/, "");
  let isFile = false;
  try { isFile = statSync(p).isFile(); } catch {}
  if (isFile) { const i = p.lastIndexOf("/"); return { cwd: p.slice(0, i) || "/", arg: [p.slice(i + 1)], root: p.slice(0, i) }; }
  return { cwd: p, arg: [] as string[], root: p };
}
const prefix = (root: string, lines: string[]) => lines.map((l) => (l === "--" ? l : `${root}/${l.replace(/^\.\//, "")}`));
const slice = (lines: string[], offset = 0, limit = 250) => {
  const s = lines.slice(offset, offset + limit);
  return lines.length > offset + limit ? [...s, `[${lines.length - offset - limit} more; raise head_limit/limit or narrow the search]`] : s;
};

async function grepQuery(q: any): Promise<string> {
  const mode = q.output_mode ?? "files_with_matches";
  const args = ["--hidden", "-g", "!.git", "--no-messages", "--path-separator", "/", "-H", "--max-columns", "300", "--max-columns-preview"];
  if (q["-i"] || q.ignore_case) args.push("-i");
  if (q.multiline) args.push("-U", "--multiline-dotall");
  if (q.type) args.push("--type", q.type);
  if (q.glob) args.push("-g", q.glob);
  if (mode === "files_with_matches") args.push("-l");
  else if (mode === "count") args.push("-c");
  else {
    if (q["-n"] !== false) args.push("-n");
    for (const k of ["-A", "-B", "-C"]) if (q[k] != null) args.push(k, String(q[k]));
  }
  const tg = target(q.path);
  args.push("--", String(q.pattern), ...tg.arg);
  const t0 = Date.now();
  const r = await rg(args, tg.cwd);
  if (r.code === 1) return `No matches · ${Date.now() - t0}ms`;
  if (r.code !== 0) return `rg error: ${r.out.trim().slice(0, 500)}`;
  const lines = prefix(tg.root, r.out.replace(/\r/g, "").split("\n").filter(Boolean));
  const unit = mode === "files_with_matches" ? "files" : mode === "count" ? "files" : "lines";
  return `${slice(lines, q.offset ?? 0, q.head_limit ?? 250).join("\n")}\n[${lines.length} ${unit} · ${Date.now() - t0}ms]`;
}

async function globQuery(q: any): Promise<string> {
  const pat = String(q.pattern).replace(/^\.\//, "");
  const tg = target(q.path);
  const args = ["--files", "--hidden", "-g", "!.git", "--no-messages", "--path-separator", "/"];
  if (q.no_ignore) args.push("--no-ignore");
  // Built-in Glob semantics: "*.md" means this folder only; use "**/*.md" to recurse.
  if (!pat.includes("/") && !pat.startsWith("**")) args.push("--max-depth", "1");
  args.push("-g", pat);
  const t0 = Date.now();
  const r = await rg(args, tg.cwd);
  if (r.code === 1 || !r.out.trim()) return `No files found · ${Date.now() - t0}ms`;
  if (r.code !== 0) return `rg error: ${r.out.trim().slice(0, 500)}`;
  let files = prefix(tg.root, r.out.replace(/\r/g, "").split("\n").filter(Boolean));
  const total = files.length;
  if (total <= 2000) {
    // newest first, like the built-in Glob
    const mt = new Map(files.map((f) => { try { return [f, statSync(f).mtimeMs] as const; } catch { return [f, 0] as const; } }));
    files.sort((a, b) => mt.get(b)! - mt.get(a)!);
  }
  return `${slice(files, q.offset ?? 0, q.limit ?? 100).join("\n")}\n[${total} files · ${Date.now() - t0}ms]`;
}

async function batch(a: any, fn: (q: any) => Promise<string>, label: (q: any) => string) {
  if (Array.isArray(a.queries) && a.queries.length) {
    const outs = await Promise.all(a.queries.map((q: any) => fn({ ...a, queries: undefined, ...q })));
    return outs.map((o, i) => `### [${i + 1}] ${label({ ...a, ...a.queries[i] })}\n${o}`).join("\n\n");
  }
  return fn(a);
}

// ---------------------------------------------------------------- MCP
const GREP_PROPS = {
  pattern: { type: "string", description: "Regex (ripgrep syntax)." },
  path: { type: "string", description: "File or folder; default is the shell's cwd." },
  glob: { type: "string", description: "File filter, e.g. *.{ts,tsx}" },
  type: { type: "string", description: "rg file type, e.g. ts, py, rust." },
  output_mode: { type: "string", enum: ["files_with_matches", "content", "count"], description: "Default files_with_matches." },
  "-i": { type: "boolean" }, "-n": { type: "boolean", description: "Line numbers in content mode, default true." },
  "-A": { type: "number" }, "-B": { type: "number" }, "-C": { type: "number" },
  multiline: { type: "boolean" }, head_limit: { type: "number", description: "Default 250." }, offset: { type: "number" },
};
const GLOB_PROPS = {
  pattern: { type: "string", description: "Glob like **/*.tsx or src/*.ts; a pattern without '/' or '**' matches only the folder itself." },
  path: { type: "string", description: "Folder; default is the shell's cwd." },
  no_ignore: { type: "boolean", description: "Include .gitignored files." },
  limit: { type: "number", description: "Default 100." }, offset: { type: "number" },
};
const TOOLS = [
  {
    name: "grep",
    title: "Search files (ripgrep)",
    annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
    description:
      "Fast ripgrep search, same options as the built-in Grep but ~10x lower latency (no per-call dispatch overhead). Put several searches in `queries` to run them in parallel in one call. Respects .gitignore, includes hidden files, skips .git.",
    _meta: { "anthropic/alwaysLoad": true },
    inputSchema: {
      type: "object",
      properties: { ...GREP_PROPS, queries: { type: "array", description: "Several searches in parallel; each item takes the same fields and inherits top-level ones.", items: { type: "object", properties: GREP_PROPS } } },
    },
  },
  {
    name: "glob",
    title: "Find files by glob",
    annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
    description:
      "Fast file finder, same pattern semantics as the built-in Glob (newest first) but ~10x lower latency. Put several patterns in `queries` to run them in parallel. Respects .gitignore unless no_ignore.",
    _meta: { "anthropic/alwaysLoad": true },
    inputSchema: {
      type: "object",
      properties: { ...GLOB_PROPS, queries: { type: "array", description: "Several globs in parallel; items inherit top-level fields.", items: { type: "object", properties: GLOB_PROPS } } },
    },
  },
  {
    name: "run",
    title: "Run shell commands",
    annotations: { readOnlyHint: false, destructiveHint: true, idempotentHint: false, openWorldHint: true },
    description:
      "Fast shell: run commands in persistent, already-warm Git Bash or PowerShell 7 (~10ms bash, ~100ms pwsh vs ~1s+ for a fresh shell). " +
      "`command` runs in the stateful primary shell (cd/env/functions persist). `commands` runs several in parallel in ONE call (fresh warm shells starting in the primary's cwd; their state is discarded) - use it to batch independent checks. " +
      "Bash output of git/ls/rg/npm/cargo/pytest/tsc and similar is auto-condensed by RTK; pass raw:true for unfiltered output. " +
      "Use built-in Bash/PowerShell for long-running, background, or interactive work.",
    _meta: { "anthropic/alwaysLoad": true },
    inputSchema: {
      type: "object",
      properties: {
        command: { type: "string", description: "Command or multi-line script for the primary shell." },
        commands: {
          type: "array", description: "Independent commands to run in parallel; strings or {command, cwd, shell}.",
          items: { anyOf: [{ type: "string" }, { type: "object", properties: { command: { type: "string" }, cwd: { type: "string" }, shell: { type: "string", enum: ["bash", "pwsh"] } }, required: ["command"] }] },
        },
        shell: { type: "string", enum: ["bash", "pwsh"], description: "Default bash." },
        cwd: { type: "string", description: "Working directory (for `command` it also becomes the shell's cwd)." },
        timeout_ms: { type: "number", description: "Per command, default 120000. On timeout that shell restarts." },
        raw: { type: "boolean", description: "Skip RTK condensing." },
        restart: { type: "boolean", description: "Restart the primary shell first to clear state." },
      },
    },
  },
  {
    name: "outline",
    title: "File symbol outline",
    annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
    description: "List symbols (functions, classes, types, headings) with line numbers for one or more files, so you can Read only the relevant ranges. Supports ts/js/py/java/c/cpp/cs/go/rs/md/css/sh/ps1.",
    _meta: { "anthropic/searchHint": "file outline symbols functions classes line numbers structure" },
    inputSchema: {
      type: "object",
      properties: {
        paths: { type: "array", items: { type: "string" }, description: "Absolute file paths." },
        max_symbols: { type: "number", description: "Per file, default 200." },
      },
      required: ["paths"],
    },
  },
  {
    name: "tree",
    title: "Directory overview",
    annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
    description: "Compact directory overview: folders sorted by size with file counts, small folders list files, big ones summarize by extension. Respects .gitignore; skips node_modules and .git. Cheaper than Glob '**/*' for orienting in a project.",
    _meta: { "anthropic/searchHint": "directory tree project structure overview folders file counts" },
    inputSchema: {
      type: "object",
      properties: {
        path: { type: "string", description: "Absolute directory path." },
        depth: { type: "number", description: "Folder depth to expand, default 3." },
        max_lines: { type: "number", description: "Default 200." },
      },
      required: ["path"],
    },
  },
];

async function callRun(a: any): Promise<{ text: string; isError: boolean }> {
  const timeout = Number(a.timeout_ms ?? 120000);
  const defShell: Shell = a.shell === "pwsh" ? "pwsh" : "bash";
  const prep = (cmd: string, shell: Shell) => (shell === "bash" && !a.raw ? rtkRewrite(cmd) : cmd);
  if (Array.isArray(a.commands) && a.commands.length) {
    const baseCwd = a.cwd ?? getPrimary("bash").cwd ?? undefined;
    const items = a.commands.map((c: any) => (typeof c === "string" ? { command: c } : c));
    const results = await Promise.all(items.map(async (it: any) => {
      const shell: Shell = it.shell === "pwsh" ? "pwsh" : it.shell === "bash" ? "bash" : defShell;
      const cmd = prep(String(it.command), shell);
      const s = takeSpare(shell);
      try { return { it, cmd, r: await s.run(cmd, it.cwd ?? baseCwd, timeout) }; } finally { s.kill(); }
    }));
    const text = results.map(({ it, cmd, r }, i) => `### [${i + 1}] ${String(it.command).split("\n")[0].slice(0, 100)}\n${fmt({ ...r, out: clip(r.out, MAX_OUT / items.length) }, cmd !== it.command ? cmd : undefined)}`).join("\n\n");
    return { text, isError: results.some(({ r }) => r.timedOut || (r.code !== null && r.code !== 0)) };
  }
  if (typeof a.command !== "string") return { text: "Provide `command` or `commands`.", isError: true };
  const p = getPrimary(defShell);
  if (a.restart) p.restart();
  const cmd = prep(a.command, defShell);
  const r = await p.run(cmd, a.cwd, timeout);
  return { text: fmt({ ...r, out: clip(r.out) }, cmd !== a.command ? cmd : undefined), isError: r.timedOut || (r.code !== null && r.code !== 0) };
}

const send = (o: unknown) => process.stdout.write(JSON.stringify(o) + "\n");
async function handle(msg: any) {
  const { id, method, params } = msg;
  if (method === "initialize") return send({ jsonrpc: "2.0", id, result: { protocolVersion: params?.protocolVersion ?? "2025-03-26", capabilities: { tools: {} }, serverInfo: { name: "fastterm", version: "2.0.0" } } });
  if (method === "tools/list") return send({ jsonrpc: "2.0", id, result: { tools: TOOLS } });
  if (method === "ping") return send({ jsonrpc: "2.0", id, result: {} });
  if (method === "tools/call") {
    const a = params?.arguments ?? {};
    let res: { text: string; isError: boolean };
    try {
      if (params?.name === "run") res = await callRun(a);
      else if (params?.name === "grep") res = { text: clip(await batch(a, grepQuery, (q) => `/${q.pattern}/ in ${q.path ?? "cwd"}`)), isError: false };
      else if (params?.name === "glob") res = { text: clip(await batch(a, globQuery, (q) => `${q.pattern} in ${q.path ?? "cwd"}`)), isError: false };
      else if (params?.name === "outline") {
        const max = Number(a.max_symbols ?? 200);
        res = { text: clip((a.paths ?? []).map((p: string) => outlineFile(p, max)).join("\n\n")), isError: false };
      } else if (params?.name === "tree") res = { text: tree(String(a.path), Number(a.depth ?? 3), Number(a.max_lines ?? 200)), isError: false };
      else res = { text: `unknown tool ${params?.name}`, isError: true };
    } catch (e: any) { res = { text: `term error: ${e?.message ?? e}`, isError: true }; }
    return send({ jsonrpc: "2.0", id, result: { content: [{ type: "text", text: res.text }], isError: res.isError } });
  }
  if (id !== undefined) send({ jsonrpc: "2.0", id, error: { code: -32601, message: `unknown method ${method}` } });
}

let inBuf = "";
process.stdin.on("data", (d) => {
  inBuf += d.toString("utf8");
  let i;
  while ((i = inBuf.indexOf("\n")) >= 0) {
    const line = inBuf.slice(0, i).trim(); inBuf = inBuf.slice(i + 1);
    if (line) { try { handle(JSON.parse(line)); } catch {} }
  }
});
const shutdown = () => { for (const s of [...Object.values(primary), ...spares]) s?.kill(); process.exit(0); };
process.stdin.on("end", shutdown);
process.stdin.on("close", shutdown);
