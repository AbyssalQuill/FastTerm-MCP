// FastTerm MCP setup: register term with Claude Code, apply the env settings, add the CLAUDE.md
// rules, fix RTK's grep rewrite, and optionally wrap slow MCP servers with fastboot.
// Every change is recorded in install-state.json so `uninstall` restores exactly what was there.
//
//   bun setup/configure.ts install [--fastboot a,b] [--codex] [--no-claude-md] [--no-agents-md] [--no-settings] [--force]
//   bun setup/configure.ts uninstall
//   bun setup/configure.ts status
//
// FASTTERM_HOME / FASTTERM_APPDATA override the user profile / %APPDATA% (used for sandbox tests).
import { readFileSync, writeFileSync, existsSync, mkdirSync, copyFileSync, rmSync } from "node:fs";
import { join, dirname } from "node:path";
import { homedir } from "node:os";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { wrap, unwrap } from "../fastboot/fbctl.ts";

const ROOT = dirname(dirname(fileURLToPath(import.meta.url))).replace(/\\/g, "/");
const HOME = process.env.FASTTERM_HOME ?? process.env.USERPROFILE ?? homedir();
const APPDATA = process.env.FASTTERM_APPDATA ?? process.env.APPDATA ?? join(HOME, "AppData", "Roaming");
const P = {
  claudeJson: join(HOME, ".claude.json"),
  settings: join(HOME, ".claude", "settings.json"),
  claudeMd: join(HOME, ".claude", "CLAUDE.md"),
  rtk: join(APPDATA, "rtk", "config.toml"),
  state: join(ROOT, "install-state.json"),
};
const LEGACY_TERM = `${ROOT}/term/server.ts`;
const START = "<!-- fastterm:start -->", END = "<!-- fastterm:end -->";
const RTK_EXCLUDE = ["grep", "egrep", "fgrep"];
const stamp = new Date().toISOString().replace(/[:.]/g, "-");

type State = {
  version: 1; root: string; installedAt: string; backups: string[];
  term: { prev: unknown | null; command?: string };
  env: Record<string, string | null>;
  claudeMd: boolean;
  rtkAdded: string[];
  fastboot: { client: "claude" | "codex"; name: string }[];
  codex?: { termAdded: boolean; termPrev: string | null; appended: string | null; agentsMd: boolean };
};

// ---------------------------------------------------------------- Codex helpers
const CODEX_TOML = join(HOME, ".codex", "config.toml");
const AGENTS_MD = join(HOME, ".codex", "AGENTS.md");
const tq = (v: string) => JSON.stringify(v); // TOML basic strings accept JSON escapes
const codexTermBlock = (command: string) => `[mcp_servers.fastterm]\ncommand = ${tq(command)}\nargs = []\n`;
// Span of the [mcp_servers.fastterm] table plus any [mcp_servers.fastterm.*] sub-tables.
function codexTermSpan(text: string): { start: number; end: number } | null {
  const headers = [...text.matchAll(/^\[([^\]\n]+)\]\s*$/gm)];
  const isTerm = (h: string) => /^mcp_servers\.("fastterm"|fastterm)(\.|$)/.test(h.trim());
  const i = headers.findIndex((h) => /^mcp_servers\.("fastterm"|fastterm)$/.test(h[1].trim()));
  if (i < 0) return null;
  let j = i + 1;
  while (j < headers.length && isTerm(headers[j][1])) j++;
  return { start: headers[i].index!, end: j < headers.length ? headers[j].index! : text.length };
}
const codexTerm = (text: string) => (Bun.TOML.parse(text) as any).mcp_servers?.fastterm;
const normalPath = (value: unknown) => typeof value === "string" ? value.replace(/\\/g, "/") : "";
function matchesTerm(entry: any, command?: string): boolean {
  if (!entry) return false;
  return command
    ? normalPath(entry.command) === command && (entry.args ?? []).length === 0
    : normalPath(entry.args?.[0]) === LEGACY_TERM;
}

const readText = (f: string) => (existsSync(f) ? readFileSync(f, "utf8") : "");
const readJson = (f: string, d: any) => (existsSync(f) ? JSON.parse(readFileSync(f, "utf8")) : d);
function write(f: string, s: string) { mkdirSync(dirname(f), { recursive: true }); writeFileSync(f, s); }
function backup(st: State, f: string) {
  if (!existsSync(f)) return;
  const b = `${f}.fastterm-bak-${stamp}`;
  copyFileSync(f, b);
  st.backups.push(b);
}
const log = (s: string) => console.log("  " + s);

// ---------------------------------------------------------------- pieces
function stripBlock(text: string) {
  const i = text.indexOf(START), j = text.indexOf(END);
  if (i < 0 || j < i) return text;
  return (text.slice(0, i).replace(/\s*$/, "") + text.slice(j + END.length).replace(/^\s*\n?/, "\n")).replace(/\n*$/, "\n").replace(/^\n$/, "");
}

function rtkEdit(add: string[], remove: string[]): string[] {
  let t = readText(P.rtk);
  if (!t) return [];
  const line = /^(exclude_commands\s*=\s*\[)([^\]]*)(\])/m;
  if (!line.test(t)) {
    if (!add.length) return [];
    t = /^\[hooks\]\s*$/m.test(t) ? t.replace(/^\[hooks\]\s*$/m, (h) => `${h}\nexclude_commands = []`) : `${t.replace(/\n*$/, "\n")}\n[hooks]\nexclude_commands = []\n`;
  }
  const m = line.exec(t)!;
  const items = [...m[2].matchAll(/"([^"]*)"/g)].map((x) => x[1]);
  const added = add.filter((a) => !items.includes(a));
  const next = [...items.filter((i) => !remove.includes(i)), ...added];
  if (!added.length && next.length === items.length) return [];
  write(P.rtk, t.replace(line, `${m[1]}${next.map((x) => JSON.stringify(x)).join(", ")}${m[3]}`));
  return added;
}

// ---------------------------------------------------------------- install
function install(args: string[]) {
  const opt = (k: string) => args.includes(k);
  const termExe = opt("--term-exe") ? args[args.indexOf("--term-exe") + 1] : undefined;
  if (!termExe || !/^fastterm-rust-[a-f0-9]{16}\.exe$/.test(termExe)) {
    throw new Error("Run install.ps1 to build and select the FastTerm Rust executable.");
  }
  const termCommand = `${ROOT}/term/bin/${termExe}`;
  if (!existsSync(termCommand)) throw new Error(`Missing FastTerm executable: ${termCommand}`);
  const fbArg = args[args.indexOf("--fastboot") + 1];
  const fbNames = args.includes("--fastboot") && fbArg ? fbArg.split(",").map((s) => s.trim()).filter(Boolean) : [];
  if (existsSync(P.state)) {
    if (!opt("--force")) { console.error("FastTerm MCP is already installed here. Run uninstall first, or pass --force."); process.exit(1); }
    uninstall();
  }
  const st: State = { version: 1, root: ROOT, installedAt: new Date().toISOString(), backups: [], term: { prev: null, command: termCommand }, env: {}, claudeMd: false, rtkAdded: [], fastboot: [] };
  // Saved after every step, so a failed install can still be undone with `uninstall`.
  const save = () => write(P.state, JSON.stringify(st, null, 2));
  process.on("exit", (code) => { if (code) console.error("Install stopped early; run uninstall to undo the steps already applied."); });
  console.log(`Installing FastTerm MCP from ${ROOT}`);

  // 1. register term (user scope)
  backup(st, P.claudeJson);
  const cj = readJson(P.claudeJson, {});
  cj.mcpServers ??= {};
  st.term.prev = cj.mcpServers.fastterm ?? null;
  cj.mcpServers.fastterm = { type: "stdio", command: termCommand, args: [], env: {} };
  write(P.claudeJson, JSON.stringify(cj, null, 2));
  save();
  log(`registered MCP server "fastterm" -> ${termCommand}`);

  // 2. env settings
  if (!opt("--no-settings")) {
    backup(st, P.settings);
    const s = readJson(P.settings, {});
    s.env ??= {};
    const want: Record<string, string> = JSON.parse(readFileSync(join(ROOT, "templates", "settings.env.json"), "utf8"));
    if (!Bun.which("rg")) { delete want.USE_BUILTIN_RIPGREP; log("ripgrep not on PATH: keeping Claude's bundled ripgrep"); }
    for (const [k, v] of Object.entries(want)) { st.env[k] = k in s.env ? s.env[k] : null; s.env[k] = v; }
    write(P.settings, JSON.stringify(s, null, 2));
    save();
    log(`settings env: ${Object.entries(want).map(([k, v]) => `${k}=${v}`).join(", ")}`);
  }

  // 3. CLAUDE.md rules
  if (!opt("--no-claude-md")) {
    backup(st, P.claudeMd);
    const snippet = readFileSync(join(ROOT, "templates", "CLAUDE.md.snippet"), "utf8").trim();
    const base = stripBlock(readText(P.claudeMd)).replace(/\s*$/, "");
    write(P.claudeMd, `${base ? base + "\n\n" : ""}${START}\n${snippet}\n${END}\n`);
    st.claudeMd = true;
    save();
    log(`CLAUDE.md: added the FastTerm MCP block (${P.claudeMd})`);
  }

  // 4. RTK: `rtk grep` mangles brace regexes, so keep grep out of its rewrites
  const rtk = Bun.which("rtk");
  if (rtk && !existsSync(P.rtk) && !process.env.FASTTERM_APPDATA) spawnSync(rtk, ["config", "--create"]);
  if (existsSync(P.rtk)) {
    backup(st, P.rtk);
    st.rtkAdded = rtkEdit(RTK_EXCLUDE, []);
    save();
    log(st.rtkAdded.length ? `RTK: excluded ${st.rtkAdded.join(", ")} from rewriting` : "RTK: grep already excluded");
  } else log(rtk ? "RTK: no config file, skipped" : "RTK not installed: output condensing off (optional)");

  // 5. Codex: register term and add the AGENTS.md block
  if (opt("--codex")) {
    if (!existsSync(CODEX_TOML)) log("Codex: no ~/.codex/config.toml, skipped");
    else {
      backup(st, CODEX_TOML);
      const text = readFileSync(CODEX_TOML, "utf8");
      const span = codexTermSpan(text);
      st.codex = { termAdded: false, termPrev: span ? text.slice(span.start, span.end) : null, appended: null, agentsMd: false };
      let out: string;
      if (span) out = text.slice(0, span.start) + codexTermBlock(termCommand) + (span.end < text.length ? "\n" : "") + text.slice(span.end);
      else { st.codex.appended = (text.endsWith("\n") || !text ? "" : "\n") + "\n" + codexTermBlock(termCommand); out = text + st.codex.appended; }
      if (!matchesTerm(codexTerm(out), termCommand)) throw new Error("Codex config validation failed; nothing written");
      write(CODEX_TOML, out);
      st.codex.termAdded = true;
      save();
      log(`Codex: registered MCP server "fastterm" (${CODEX_TOML})`);
      if (!opt("--no-agents-md")) {
        backup(st, AGENTS_MD);
        const snippet = readFileSync(join(ROOT, "templates", "AGENTS.md.snippet"), "utf8").trim();
        const base = stripBlock(readText(AGENTS_MD)).replace(/\s*$/, "");
        write(AGENTS_MD, `${base ? base + "\n\n" : ""}${START}\n${snippet}\n${END}\n`);
        st.codex.agentsMd = true;
        save();
        log(`Codex: added the FastTerm MCP block to ${AGENTS_MD}`);
      }
    }
  }

  // 6. fastboot
  for (const name of fbNames)
    for (const client of (opt("--codex") ? ["claude", "codex"] : ["claude"]) as ("claude" | "codex")[]) {
      const msg = wrap(client, name);
      log(`fastboot ${msg}`);
      if (msg.endsWith(" wrapped") || msg.endsWith(": ok")) { st.fastboot.push({ client, name }); save(); }
    }

  save();
  console.log(`Done. Backups: ${st.backups.length}. Start a new Claude Code (or Codex) session to use fastterm.`);
}

// ---------------------------------------------------------------- uninstall
function uninstall() {
  if (!existsSync(P.state)) { console.log("FastTerm MCP is not installed from this folder (no install-state.json)."); return; }
  const st: State = JSON.parse(readFileSync(P.state, "utf8"));
  console.log(`Uninstalling FastTerm MCP (${st.root})`);

  for (const { client, name } of st.fastboot) log(`fastboot ${unwrap(client, name)}`);

  if (existsSync(P.claudeJson)) {
    const cj = readJson(P.claudeJson, {});
    const cur = cj.mcpServers?.fastterm;
    if (matchesTerm(cur, st.term.command)) {
      if (st.term.prev === null) delete cj.mcpServers.fastterm; else cj.mcpServers.fastterm = st.term.prev;
      write(P.claudeJson, JSON.stringify(cj, null, 2));
      log(st.term.prev === null ? 'removed MCP server "fastterm"' : 'restored the previous "fastterm" entry');
    } else log('"fastterm" was changed since install; left as is');
  }

  if (Object.keys(st.env).length && existsSync(P.settings)) {
    const s = readJson(P.settings, {});
    s.env ??= {};
    for (const [k, prev] of Object.entries(st.env)) { if (prev === null) delete s.env[k]; else s.env[k] = prev; }
    if (!Object.keys(s.env).length) delete s.env;
    write(P.settings, JSON.stringify(s, null, 2));
    log(`settings env restored: ${Object.keys(st.env).join(", ")}`);
  }

  if (st.claudeMd && existsSync(P.claudeMd)) {
    const t = stripBlock(readText(P.claudeMd));
    if (t.trim()) write(P.claudeMd, t); else rmSync(P.claudeMd);
    log("CLAUDE.md: removed the FastTerm MCP block");
  }

  if (st.rtkAdded.length) { rtkEdit([], st.rtkAdded); log(`RTK: removed ${st.rtkAdded.join(", ")} from exclude_commands`); }

  if (st.codex?.termAdded && existsSync(CODEX_TOML)) {
    const text = readFileSync(CODEX_TOML, "utf8");
    const span = codexTermSpan(text);
    if (!span || !matchesTerm(codexTerm(text), st.term.command)) log('Codex: "fastterm" was changed since install; left as is');
    else {
      let out: string;
      if (st.codex.termPrev !== null) out = text.slice(0, span.start) + st.codex.termPrev + text.slice(span.end).replace(/^\n/, "");
      else if (st.codex.appended && text.endsWith(st.codex.appended)) out = text.slice(0, text.length - st.codex.appended.length);
      else out = text.slice(0, span.start).replace(/\n+$/, "\n") + text.slice(span.end);
      write(CODEX_TOML, out);
      log(st.codex.termPrev !== null ? 'Codex: restored the previous "fastterm" entry' : 'Codex: removed MCP server "fastterm"');
    }
  }
  if (st.codex?.agentsMd && existsSync(AGENTS_MD)) {
    const t = stripBlock(readText(AGENTS_MD));
    if (t.trim()) write(AGENTS_MD, t); else rmSync(AGENTS_MD);
    log("Codex: removed the FastTerm MCP block from AGENTS.md");
  }

  rmSync(P.state);
  console.log(`Done. Backups from install are kept next to each file (*.fastterm-bak-*).`);
}

function status() {
  const cj = readJson(P.claudeJson, {});
  console.log(`root:      ${ROOT}`);
  console.log(`installed: ${existsSync(P.state) ? "yes" : "no"}`);
  console.log(`term:      ${cj.mcpServers?.fastterm?.command ?? "not registered"}`);
  console.log(`codex:     ${existsSync(CODEX_TOML) ? (codexTerm(readText(CODEX_TOML))?.command ?? "term not registered") : "term not registered"}`);
  for (const t of ["bun", "git", "rg", "pwsh", "rtk"]) console.log(`${t.padEnd(10)} ${Bun.which(t) ?? "missing"}`);
}

const [cmd, ...rest] = process.argv.slice(2);
if (cmd === "install") install(rest);
else if (cmd === "uninstall") uninstall();
else if (cmd === "status") status();
else { console.log("usage: bun setup/configure.ts install [--fastboot a,b] [--codex] [--no-claude-md] [--no-agents-md] [--no-settings] [--force] | uninstall | status"); process.exitCode = 2; }
