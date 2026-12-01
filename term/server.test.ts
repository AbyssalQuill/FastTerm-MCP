// Protocol-level tests for the TypeScript server: `bun test term/server.test.ts`.
// TERM_SPARES=0 and a stand-in TERM_BASH/TERM_PWSH keep these off Git Bash and PowerShell, so they run on any OS.
import { test, expect, beforeAll, afterAll } from "bun:test";
import { spawn, type ChildProcess } from "node:child_process";
import { fileURLToPath } from "node:url";

let proc: ChildProcess;
let buf = "";
let nextId = 0;
const pending = new Map<number, (m: any) => void>();

const req = (method: string, params?: unknown) =>
  new Promise<any>((resolve) => {
    const id = ++nextId;
    pending.set(id, resolve);
    proc.stdin!.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
  });

beforeAll(async () => {
  proc = spawn(process.execPath, [fileURLToPath(new URL("./server.ts", import.meta.url))], { stdio: ["pipe", "pipe", "ignore"], env: { ...process.env, TERM_SPARES: "0", TERM_BASH: "/bin/bash", TERM_PWSH: "/bin/bash" } });
  proc.stdout!.on("data", (d: Buffer) => {
    buf += d.toString("utf8");
    let i;
    while ((i = buf.indexOf("\n")) >= 0) {
      const m = JSON.parse(buf.slice(0, i));
      buf = buf.slice(i + 1);
      pending.get(m.id)?.(m);
      pending.delete(m.id);
    }
  });
  await req("initialize", { protocolVersion: "2025-03-26" });
});

afterAll(() => { proc.stdin!.end(); proc.kill(); });

test("tools/list exposes the five tools with title, schema and annotations", async () => {
  const { tools } = (await req("tools/list")).result;
  expect(tools.map((t: any) => t.name)).toEqual(["grep", "glob", "run", "outline", "tree"]);
  for (const t of tools) {
    expect(typeof t.title).toBe("string");
    expect(t.inputSchema.type).toBe("object");
    for (const h of ["readOnlyHint", "destructiveHint", "idempotentHint", "openWorldHint"]) {
      expect(typeof t.annotations[h]).toBe("boolean");
    }
    for (const r of t.inputSchema.required ?? []) expect(t.inputSchema.properties).toHaveProperty(r);
  }
});

test("only run is destructive", async () => {
  const { tools } = (await req("tools/list")).result;
  for (const t of tools) {
    expect(t.annotations.destructiveHint).toBe(t.name === "run");
    expect(t.annotations.readOnlyHint).toBe(t.name !== "run");
  }
});

test("unknown tool returns isError instead of crashing", async () => {
  const r = (await req("tools/call", { name: "nope", arguments: {} })).result;
  expect(r.isError).toBe(true);
  expect(r.content[0].text).toContain("unknown tool");
});

test("run without a command reports an error", async () => {
  const r = (await req("tools/call", { name: "run", arguments: {} })).result;
  expect(r.isError).toBe(true);
});

test("tree lists this folder", async () => {
  const dir = fileURLToPath(new URL(".", import.meta.url));
  const r = (await req("tools/call", { name: "tree", arguments: { path: dir, depth: 1 } })).result;
  expect(r.isError).toBe(false);
  expect(r.content[0].text).toContain("server.ts");
});

test("unknown method returns a JSON-RPC error", async () => {
  const m = await req("does/not/exist");
  expect(m.error.code).toBe(-32601);
});
