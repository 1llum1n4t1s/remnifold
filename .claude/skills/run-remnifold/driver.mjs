// 実物の Worker（server/src/index.ts）を workerd でローカル起動し、debug 版の remnifold（MCP / stdio）で
// 保存 -> 検索 -> 全文取得まで通す。D1 は Durable Object の SQLite、AI と Vectorize は固定応答の代用。
// Cloudflare へは接続しない。画面は出ない。
// 使い方（リポジトリ直下）: bun --no-env-file .claude/skills/run-remnifold/driver.mjs [作業フォルダー]
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import net from "node:net";
import readline from "node:readline";
import { spawn, execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../..");
const slash = (p) => p.replaceAll("\\", "/");
const outDir = path.resolve(process.argv[2] ?? path.join(os.tmpdir(), "run-remnifold"));
fs.mkdirSync(outDir, { recursive: true });
const work = fs.mkdtempSync(path.join(outDir, "work-"));
const KEY = "local-driver-key";

// `cargo xtask prepare` が .devtools へ置く固定版のツール
const tools = JSON.parse(fs.readFileSync(path.join(REPO, "dev/toolchain.json"), "utf8")).targets["x86_64-pc-windows-msvc"];
const tool = (name) => path.join(REPO, ".devtools/x86_64-pc-windows-msvc", `${name}-${tools[name].version}`, tools[name].entry);

const migrations = fs.readdirSync(path.join(REPO, "server/migrations")).filter((f) => f.endsWith(".sql")).sort();
fs.writeFileSync(path.join(work, "migrations.mjs"),
  migrations.map((f, i) => `import m${i} from ${JSON.stringify(slash(path.join(REPO, "server/migrations", f)))};`).join("\n")
  + `\nexport const migrations=[${migrations.map((f, i) => `{name:${JSON.stringify(f)},sql:m${i}}`).join(",")}];\n`
  + `export function applyMigrations(db){for(const m of migrations)db.exec(m.sql);}\n`);
const from = (p) => JSON.stringify(slash(path.join(REPO, p)));
fs.writeFileSync(path.join(work, "entry.mjs"), `
import { bindStorage, DatabaseSync } from ${from("server/tests/support/sqlite.mjs")};
import { adapter } from ${from("server/tests/d1-adapter.mjs")};
import { applyMigrations } from "remnifold:migrations";
import worker from ${from("server/src/index.ts")};
export class Db {
  constructor(ctx) { this.ctx = ctx; }
  env() {
    if (this.cached) return this.cached;
    bindStorage(this.ctx);
    const db = new DatabaseSync(":memory:");
    applyMigrations(db);
    const vectors = new Map();
    const embedding = Array.from({ length: 1024 }, (_, i) => (i === 0 ? 1 : 0));
    return this.cached = { DB: adapter(db), MEMORY_API_KEY: ${JSON.stringify(KEY)}, AI_ENRICHMENT_MODE: "off",
      AI: { run: async () => ({ data: [embedding] }) },
      MEMORY_VECTORS: {
        upsert: async (rows) => { for (const r of rows) vectors.set(r.id, r); return { mutationId: "local" }; },
        deleteByIds: async (ids) => { for (const id of ids) vectors.delete(id); return {}; },
        getByIds: async (ids) => ids.flatMap((id) => (vectors.has(id) ? [vectors.get(id)] : [])),
        query: async (_v, o) => ({ matches: [...vectors.values()].filter((r) => !o?.namespace || r.namespace === o.namespace)
          .map((r) => ({ id: r.id, score: 0.99, metadata: r.metadata })).slice(0, o?.topK ?? 20), count: vectors.size }),
      } };
  }
  fetch(request) { return worker.fetch(request, this.env(), { waitUntil: (p) => this.ctx.waitUntil(p) }); }
}
export default { fetch: (request, env) => env.DB.get(env.DB.idFromName("local")).fetch(request) };
`);
execFileSync(tool("esbuild"), [path.join(work, "entry.mjs"), "--bundle", "--format=esm", "--platform=browser",
  "--loader:.sql=text", `--alias:remnifold:migrations=${slash(path.join(work, "migrations.mjs"))}`,
  `--outfile=${path.join(work, "index.js")}`, "--log-level=warning"], { cwd: REPO, stdio: "inherit" });

const port = await new Promise((ok) => {
  const s = net.createServer().listen(0, "127.0.0.1", () => { const p = s.address().port; s.close(() => ok(p)); });
});
fs.mkdirSync(path.join(work, "state"));
fs.writeFileSync(path.join(work, "worker.capnp"), `using Workerd = import "/workerd/workerd.capnp";
const config :Workerd.Config = (
 services = [(name = "main", worker = .worker), (name = "do-files", disk = (path = ${JSON.stringify(slash(path.join(work, "state")))}, writable = true))],
 sockets = [(name = "http", address = "127.0.0.1:${port}", http = (), service = "main")]);
const worker :Workerd.Worker = (
 modules = [(name = "index.js", esModule = embed "index.js")], compatibilityDate = "2026-11-02",
 bindings = [(name = "DB", durableObjectNamespace = "Db")],
 durableObjectNamespaces = [(className = "Db", uniqueKey = "local", enableSql = true, preventEviction = true)],
 durableObjectStorage = (localDisk = "do-files"));
`);

let server, mcp;
try {
  server = spawn(tool("workerd"), ["serve", path.join(work, "worker.capnp")], { windowsHide: true });
  let log = "";
  server.stderr.on("data", (d) => (log += d));
  const base = `http://127.0.0.1:${port}`;
  for (let i = 0; ; i++) {
    if (server.exitCode !== null || i > 150) throw new Error(`workerd が起動しない:\n${log}`);
    if (await fetch(`${base}/v3/documents/list`, { method: "POST", signal: AbortSignal.timeout(2000),
      headers: { authorization: `Bearer ${KEY}`, "content-type": "application/json" }, body: "{}" })
      .then((r) => r.ok, () => false)) break;
    await new Promise((r) => setTimeout(r, 200));
  }
  console.log(`サーバー起動: PID ${server.pid} ${base}`);

  // 本人の設定・状態・鍵を継がない
  const env = Object.fromEntries(Object.entries(process.env)
    .filter(([k]) => !/^(REMNIFOLD_|KAGAYOI_MEMORY_|SUPERMEMORY_|CLOUDFLARE_)|_PROXY$/i.test(k)));
  const home = path.join(work, "home");
  fs.mkdirSync(home);
  Object.assign(env, { REMNIFOLD_HOME: home, REMNIFOLD_API_URL: base, REMNIFOLD_API_KEY: KEY, HOME: home,
    USERPROFILE: home, LOCALAPPDATA: path.join(home, "local"), CODEX_HOME: path.join(home, ".codex"),
    CLAUDE_CONFIG_DIR: path.join(home, ".claude") });
  mcp = spawn(path.join(REPO, "target/debug/remnifold.exe"), ["mcp"], { env, cwd: home, windowsHide: true });
  mcp.stderr.on("data", (d) => process.stderr.write(d));
  const lines = readline.createInterface({ input: mcp.stdout });
  const pending = new Map();
  lines.on("line", (l) => { const m = JSON.parse(l); pending.get(m.id)?.(m); });
  let id = 0;
  const rpc = (method, params) => new Promise((ok, ng) => {
    const timer = setTimeout(() => ng(new Error(`MCP 応答なし: ${method}`)), 30000);
    pending.set(++id, (m) => { clearTimeout(timer); m.error || m.result?.isError ? ng(new Error(JSON.stringify(m))) : ok(m.result); });
    mcp.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
  });
  const call = async (name, args) => (await rpc("tools/call", { name, arguments: args })).content.map((c) => c.text).join("\n");

  await rpc("initialize", { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "driver", version: "1" } });
  console.log(`MCP tools: ${(await rpc("tools/list", {})).tools.map((t) => t.name).join(", ")}`);
  console.log(`add_memory: ${(await call("add_memory", { content: "折り鶴の確認メモ: 対角線で折る", sourceFolder: home })).slice(0, 200)}`);
  const found = await call("search_memory", { query: "折り鶴" });
  console.log(`search_memory: ${found.slice(0, 400)}`);
  const listed = await call("listDocuments", {});
  const docId = listed.match(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|doc[_-][\w-]+/i)?.[0];
  if (!docId) throw new Error(`文書 ID が取れない: ${listed.slice(0, 400)}`);
  const doc = await call("getDocument", { documentId: docId });
  if (!doc.includes("対角線")) throw new Error(`本文がない: ${doc.slice(0, 400)}`);
  console.log("getDocument: 保存した本文を読み戻せた\nOK");
} finally {
  for (const p of [mcp, server]) {
    if (p && p.exitCode === null) { p.kill(); await new Promise((r) => p.once("exit", r)); }
  }
  await new Promise((r) => setTimeout(r, 300));
  fs.rmSync(work, { recursive: true, force: true, maxRetries: 10, retryDelay: 300 });
}
